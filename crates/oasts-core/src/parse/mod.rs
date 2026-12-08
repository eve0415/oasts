//! OpenAPI 3.0/3.1/3.2 parsing into the version-neutral IR.

use std::collections::hash_map::Entry;

use foldhash::{HashMap, HashMapExt, HashSet, HashSetExt};
use rayon::prelude::*;
use serde_json::{Map, Value};

use crate::diag::{Diagnostic, DiagnosticSink, Severity};
use crate::ir::{
    AdditionalMethod, AdditionalProperties, ArrayConstraints, Body, Callback, CallbackExpression,
    ConditionalApplicator, ContainsApplicator, Discriminator, EncodingHeader, EncodingObject,
    EnumExtensionData, ExampleValue, ExclusiveBound, FIXED_METHODS, FiniteConstraint, FixedMethod,
    Ir, Link, LinkTarget, MappingTarget, MediaType, MethodKind, NamedSchema, NamedSecurityScheme,
    NumericConstraints, OAuthFlow, OAuthFlows, OasVersion, ObjectConstraints, Operation, Param,
    ParamLocation, ParamStyle, PatternProperty, PatternPropertyKey, PrimitiveType, PropMeta,
    QUERY_METHOD, QuerystringParam, RemovedDeclarations, ResponseEntry, ResponseHeader,
    ResponseStatus, SchemaDocs, SchemaMeta, SchemaNode, SchemaRef, SecKind, SecurityRequirement,
    Segment, SegmentPart, Sequence, ServerEntry, ServerVariable, SourceRef, SseData,
    StringConstraints, TupleRest, ValidationApplicators, Webhook, box_if_populated,
    is_root_component_pointer,
};
use crate::loader::{
    DocId, DocumentGraph, DynamicResolution, SECURITY_SCHEME_TYPES, append_pointer,
    append_pointer_index, may_name_security_scheme,
};
use crate::media::{admits_form_data, canonical_content_key};
use crate::semantic::CODE_ENUM_RULE_14;

pub(crate) const CODE_VERSION: &str = "OASTS2101";
pub(crate) const CODE_SHAPE: &str = "OASTS2102";
const CODE_RESPONSE_STATUS: &str = "OASTS2103";
const CODE_OPERATION_REF: &str = "OASTS2104";
/// An `additionalOperations` key OpenAPI 3.2 forbids: one that is not an HTTP method token, or one a request sends as a method a fixed path item field defines.
const CODE_ADDITIONAL_METHOD: &str = "OASTS2109";
/// A status range written in lowercase. OpenAPI specifies the uppercase wildcard, but real
/// documents ship `4xx`, so it is canonicalized and reported rather than rejected.
const CODE_RESPONSE_STATUS_CASE: &str = "OASTS2105";
/// Two keys in one responses object that name the same status once canonicalized.
const CODE_RESPONSE_STATUS_DUPLICATE: &str = "OASTS2106";
/// A referenced OpenAPI document declaring a different minor line from the entry document. One compile reads every document under one line, so it is interpreted under the entry's.
const CODE_VERSION_MISMATCH: &str = "OASTS2108";
/// An OpenAPI 3.2 `itemSchema` this compiler does not apply: on a request body or response media type that is not sequential, or in parameter, header or querystring `content`, which is read as one value.
const CODE_ITEM_SCHEMA_IGNORED: &str = "OASTS2110";
/// An OpenAPI 3.2 `encoding` beside `prefixEncoding` or `itemEncoding` in one Media Type Object or one Encoding Object, which §4.14.1 and §4.15.1.1 forbid. `encoding` is kept and the positional fields are ignored.
const CODE_ENCODING_CONFLICT: &str = "OASTS2125";
/// An OpenAPI 3.2 positional or nested encoding field, or an RFC 6570 field of a positional part, that cannot apply where it is declared and is ignored.
const CODE_ENCODING_IGNORED: &str = "OASTS2126";
const CODE_MEDIA_TYPE: &str = "OASTS2111";
const CODE_DUPLICATE_MEDIA_TYPE: &str = "OASTS2112";
const CODE_RESERVED_HEADER_PARAMETER: &str = "OASTS2113";
const CODE_HEADER_CONTENT_TYPE: &str = "OASTS2114";
const CODE_HEADER_DUPLICATE: &str = "OASTS2115";
/// An OpenAPI 3.2 `in: querystring` parameter that does not take the form the Parameter Object requires: exactly one `content` entry, and none of `style`, `explode`, `allowReserved` or `schema`.
const CODE_QUERYSTRING_SHAPE: &str = "OASTS2116";
/// An operation whose parameters, merged with its path item's, hold more than one querystring parameter, or a querystring parameter beside an `in: query` one.
const CODE_QUERYSTRING_CONFLICT: &str = "OASTS2117";
/// An OpenAPI 3.2 sequential media type whose `schema`, which describes the whole sequence as an array, is not an array schema, so it cannot type each item.
const CODE_SEQUENCE_SCHEMA_NOT_ARRAY: &str = "OASTS2118";
/// An OpenAPI 3.2 component security scheme name that looks like a URI reference. A requirement key equal to a component name is read as that name, so such a name can capture a key meant as a URI (OAS 3.2 §4.30, §6.3).
const CODE_SECURITY_SCHEME_URI_NAME: &str = "OASTS2119";
/// A Security Scheme Object field that is ignored: a non-boolean OpenAPI 3.2 `deprecated`, an `oauth2MetadataUrl` on a scheme that is not `oauth2`, or one that is not an absolute `https` URL.
const CODE_SECURITY_SCHEME_FIELD: &str = "OASTS2120";
/// An OpenAPI 3.2 Example Object combining fields §4.19.1 forbids together, or a `serializedValue` that is not a string.
const CODE_EXAMPLE_FIELDS: &str = "OASTS2131";
const CODE_SERVER_VAR_ENUM_EMPTY: &str = "OASTS2121";
const CODE_SERVER_VAR_DEFAULT: &str = "OASTS2122";
const CODE_WEBHOOKS_VERSION: &str = "OASTS2123";
/// A variable named more than once in one server URL template, which OpenAPI 3.2 §4.6 forbids.
const CODE_SERVER_VAR_REPEATED: &str = "OASTS2124";
const CODE_UNSUPPORTED: &str = "OASTS2201";
const CODE_PATH_PARAMETER: &str = "OASTS2202";
const CODE_PHANTOM_REQUIRED: &str = "OASTS2203";
const CODE_MULTIPLE_OF: &str = "OASTS2204";
/// A `jsonSchemaDialect` or `$schema` naming a dialect other than an OpenAPI one or JSON Schema 2020-12.
const CODE_UNRECOGNIZED_DIALECT: &str = "OASTS2206";
/// A narrowing schema keyword the emitted TypeScript cannot apply. Unlike `CODE_UNSUPPORTED`, the
/// leaf does not widen to `unknown` — the sibling type survives exactly as declared and only the
/// narrowing is lost, so the emitted type is wider than the document. Reported rather than dropped
/// because a keyword is never silently ignored when doing so widens a public type; the validators
/// artifact still enforces it exactly.
const CODE_UNAPPLIED_NARROWING: &str = "OASTS2205";
const CODE_RECURSIVE_REF_TARGET: &str = "OASTS2211";
const CODE_REF_SIBLINGS: &str = "OASTS2212";
const CODE_REF_CYCLE: &str = "OASTS2213";
const CODE_REF_DEPTH: &str = "OASTS2214";
/// A `$recursiveRef` written with any value other than `"#"`. JSON Schema 2019-09 §8.2.4.2.1:
/// "The behavior of this keyword is defined only for the value '#'. Implementations MAY choose to
/// consider other values to be errors."
const CODE_RECURSIVE_REF_VALUE: &str = "OASTS2215";
/// A dynamic reference whose target genuinely depends on the path evaluation took to reach it,
/// because two or more schema resources declare the anchor it names. No single schema can stand in
/// for it, so the node widens to unknown and the validators artifact refuses rather than guessing.
const CODE_DYNAMIC_SCOPE: &str = "OASTS2216";
/// A discriminator `mapping` value that is not a JSON string. It cannot name a schema, so it drops
/// out of tag resolution — diagnosed rather than dropped silently so a malformed entry is no
/// quieter than a dangling one.
const CODE_MAPPING_VALUE_SHAPE: &str = "OASTS2221";
/// A `discriminator` on a schema with neither `oneOf` nor `anyOf`, such as a parent that other schemas extend through `allOf`. Valid input, but a discriminator is read only beside a union, so none is generated for it.
const CODE_DISCRIMINATOR_IGNORED: &str = "OASTS2222";
const CODE_LINK_TARGET: &str = "OASTS3204";
const CODE_SECURITY_FLOWS_SHAPE: &str = "OASTS5406";

/// Where a list of security requirements is written: the document and the pointer whose base its URI keys resolve against.
type SecuritySite<'ir> = (DocId, String, &'ir mut Vec<SecurityRequirement>);

/// A security requirement key's URI target, and the Security Scheme Object it reaches past any Reference Object.
#[derive(Clone)]
struct ReachedScheme<'graph> {
    target: NodeView<'graph>,
    scheme: NodeView<'graph>,
    /// The members of `scheme`, which is always an object.
    object: &'graph Map<String, Value>,
}

/// The names a scheme reached through a URI may not take: the entry document's component names, and the keys left unresolved, which the client model still looks up by name.
struct ReservedSchemeNames<'names> {
    entry: DocId,
    component_names: &'names HashSet<&'names str>,
    unresolved: &'names HashSet<String>,
}

/// The names given so far to the schemes security requirements reach, by the scheme's source, and the same names as a set for checking whether a candidate is taken.
#[derive(Default)]
struct AssignedSchemeNames {
    by_source: HashMap<SourceRef, String>,
    taken: HashSet<String>,
}

impl AssignedSchemeNames {
    /// Gives the scheme at `source` the name `name`, unless it already has one.
    fn assign(&mut self, source: SourceRef, name: &str) {
        if let Entry::Vacant(slot) = self.by_source.entry(source) {
            slot.insert(name.to_owned());
            self.taken.insert(name.to_owned());
        }
    }
}

/// Merges the entries of `requirement` that renaming gave one name into the first of them, appending the scopes it does not already list, in first-seen order.
fn merge_repeated_scheme_names(requirement: &mut SecurityRequirement) {
    let mut positions: HashMap<String, usize> = HashMap::with_capacity(requirement.len());
    let mut listed: HashMap<usize, HashSet<String>> = HashMap::new();
    let mut merged: SecurityRequirement = Vec::with_capacity(requirement.len());
    for (name, scopes) in requirement.drain(..) {
        let Some(&position) = positions.get(&name) else {
            positions.insert(name.clone(), merged.len());
            merged.push((name, scopes));
            continue;
        };
        let target = &mut merged[position].1;
        let seen = listed
            .entry(position)
            .or_insert_with(|| target.iter().cloned().collect());
        for scope in scopes {
            if seen.insert(scope.clone()) {
                target.push(scope);
            }
        }
    }
    *requirement = merged;
}

/// Collects the security requirements every operation in `operations` overrides, and those of its callbacks' operations, in source order.
fn collect_security_sites<'ir>(
    documents: &HashMap<&str, DocId>,
    operations: &'ir mut [Operation],
    sites: &mut Vec<SecuritySite<'ir>>,
) {
    for operation in operations {
        let Operation {
            security,
            source,
            callbacks,
            ..
        } = operation;
        if let Some(security) = security
            && let Some(doc_id) = documents.get(source.source_id.as_str())
        {
            sites.push((*doc_id, source.json_pointer.clone(), security));
        }
        for callback in callbacks {
            for expression in &mut callback.expressions {
                collect_security_sites(documents, &mut expression.operations, sites);
            }
        }
    }
}

/// What a path item hands every operation it declares.
#[derive(Clone, Copy)]
struct PathItemContext<'context> {
    path: Option<&'context str>,
    parameters: &'context [Param],
    querystrings: &'context [QuerystringParam],
    servers: &'context [ServerEntry],
}

/// Why OpenAPI 3.2 forbids an `additionalOperations` key, or `None` when it names an operation.
///
/// The key is the method with the capitalization the request sends, and OpenAPI 3.2 forbids only the methods the fixed fields define, which a request sends uppercase (`PATCH`).
/// Fetch uppercases six methods itself, so every spelling of those (`post`) is sent as the fixed method too.
/// Runtimes uppercase `QUERY` as well, although Fetch does not, so every spelling of `query` (`Query`) is sent as the fixed method too.
/// Any other spelling of a fixed field's name (`patch`, `Patch`) is a method of its own, since methods are case-sensitive (RFC 9110 §9.1).
fn additional_method_rejection(key: &str) -> Option<String> {
    if key.is_empty() || !key.bytes().all(crate::media::is_tchar) {
        return Some("is not an HTTP method token (RFC 9110 §9.1)".to_owned());
    }
    let field = key.to_ascii_lowercase();
    if (FIXED_METHODS.contains(&field.as_str()) || field == QUERY_METHOD)
        && key == field.to_ascii_uppercase()
    {
        return Some(format!(
            "is the method a fixed '{field}' path item field defines, which OpenAPI 3.2 forbids here"
        ));
    }
    if let Some(sent) = crate::fetch_method::normalized(key) {
        return Some(format!(
            "is sent as '{sent}', because Fetch uppercases that method; '{sent}' is the method a fixed '{field}' path item field defines, which OpenAPI 3.2 forbids here"
        ));
    }
    if let Some(sent) = crate::fetch_method::runtime_normalized(key) {
        return Some(format!(
            "is sent as '{sent}', because runtimes uppercase that method; '{sent}' is the method a fixed '{field}' path item field defines, which OpenAPI 3.2 forbids here"
        ));
    }
    None
}
const PARALLEL_PARSE_MIN_ITEMS: usize = 64;
/// The two reference keywords whose target is chosen by the dynamic scope of evaluation rather
/// than by where they are written. OpenAPI 3.1 resolves them (see `parse_dynamic_ref`); OpenAPI
/// 3.0's dialect is not JSON Schema at all, so there they stay unrepresentable.
const DYNAMIC_REF_KEYWORDS: [&str; 2] = ["$dynamicRef", "$recursiveRef"];

/// Reads an `openapi` field value as a supported OpenAPI line: `3.0.N`, `3.1.N` or `3.2.N` with a numeric patch. Every other spelling, a pre-release suffix included, is unsupported.
///
/// The one parser of the field: the loader calls it for every document whose root is an OpenAPI Object, and the parser reads the entry document's answer back from the graph.
#[must_use]
pub fn detect_version(version: &str) -> Option<OasVersion> {
    let mut parts = version.split('.');
    let (Some("3"), Some(minor), Some(patch), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    if patch.is_empty() || !patch.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    match minor {
        "0" => Some(OasVersion::V3_0),
        "1" => Some(OasVersion::V3_1),
        "2" => Some(OasVersion::V3_2),
        _ => None,
    }
}

/// The error for an `openapi` field [`detect_version`] does not accept.
pub(crate) fn unsupported_version(version: &Value, source_id: &str) -> Diagnostic {
    let written = written_version(version);
    Diagnostic::input(
        CODE_VERSION,
        format!("unsupported OpenAPI version {written}; expected 3.0.x, 3.1.x or 3.2.x"),
    )
    .with_source(source_id)
    .with_json_pointer("/openapi")
}

/// A version field's value as a message quotes it: a string in single quotes, any other value as JSON, so the YAML number `2.0` reads `2.0`.
pub(crate) fn written_version(version: &Value) -> String {
    version
        .as_str()
        .map_or_else(|| version.to_string(), |text| format!("'{text}'"))
}

/// The warning for a `$self` in a document whose own `openapi` names a line before 3.2, which keeps its retrieval URI.
pub(crate) fn self_requires_v3_2(source_id: &str) -> Diagnostic {
    let mut warning = Diagnostic::input(
        CODE_UNSUPPORTED,
        "'$self' requires OpenAPI 3.2 and is ignored",
    )
    .with_source(source_id)
    .with_json_pointer("/$self");
    warning.severity = Severity::Warning;
    warning
}

/// Which of two documents whose lines differ declared Swagger 2.0, which reads as OpenAPI 3.0 once converted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ConvertedSide {
    Neither,
    /// The referenced document, so the entry's line is 3.1 or later.
    Document,
    /// The entry document, whose line is 3.0.
    Entry,
}

/// The warning for a referenced OpenAPI document whose line differs from the entry document's, naming Swagger 2.0 for the side that declared it.
pub(crate) fn version_mismatch(
    source_id: &str,
    declared: OasVersion,
    entry: OasVersion,
    converted: ConvertedSide,
) -> Diagnostic {
    let (declared, entry) = (declared.label(), entry.label());
    let message = match converted {
        ConvertedSide::Neither => format!(
            "document declares OpenAPI {declared} but the entry document declares OpenAPI {entry}; it is interpreted under OpenAPI {entry}"
        ),
        ConvertedSide::Document => format!(
            "document declares Swagger 2.0 but the entry document declares OpenAPI {entry}; it is interpreted under OpenAPI {entry}"
        ),
        ConvertedSide::Entry => format!(
            "document declares OpenAPI {declared} but the entry document declares Swagger 2.0; it is interpreted under OpenAPI {entry}"
        ),
    };
    let mut warning = Diagnostic::input(CODE_VERSION_MISMATCH, message)
        .with_source(source_id)
        .with_json_pointer("/openapi");
    warning.severity = Severity::Warning;
    warning
}

/// The entry document's OpenAPI line, as the loader read it.
fn entry_version(graph: &DocumentGraph, sink: &mut DiagnosticSink) -> Option<OasVersion> {
    let document = graph.entry();
    if document.oas_version.is_some() {
        return document.oas_version;
    }
    sink.push(match document.value.get("openapi") {
        Some(version @ Value::String(_)) => unsupported_version(version, &document.source_id),
        _ => Diagnostic::input(
            CODE_VERSION,
            "entry document is missing a string 'openapi' field",
        )
        .with_source(&document.source_id)
        .with_json_pointer("/openapi"),
    });
    None
}

/// Parses the loaded entry document. Unsupported schema leaves remain in the
/// returned IR as `SchemaNode::Unknown` while diagnostics accumulate.
pub fn parse(graph: &DocumentGraph, sink: &mut DiagnosticSink) -> Option<Ir> {
    let version = entry_version(graph, sink)?;
    Some(Parser::new(graph, version, sink).parse_ir())
}

struct Parser<'graph, 'sink> {
    graph: &'graph DocumentGraph,
    version: OasVersion,
    sink: &'sink mut DiagnosticSink,
    entry_defs_referenced: bool,
    /// Diagnostics from parsing the per-item schemas of sequential media types and the Media Type Objects a `content` entry references. Those subtrees are often parsed elsewhere too, as the enclosing array schema, a named schema, or another use of the same component, so these are reported at the end of parsing, each only if no other parse reported it.
    held_diagnostics: Vec<Diagnostic>,
    /// Set by a dispatch branch that has proven the schema it is parsing admits no instance, and
    /// read by `parse_schema` once the dispatch returns. It is a one-schema channel: `parse_schema`
    /// saves and restores it around the call, so a nested subschema's emptiness cannot escape into
    /// its parent. Lowering has to wait for the dispatch to finish, because the dispatch is also
    /// what validates the rest of the object, and a schema that admits nothing can still be written
    /// in a document that is malformed elsewhere.
    admits_no_instance: bool,
    /// The first warning for each unrecognized schema dialect, keyed by the dialect as written, so each is reported once per compile however many schemas declare it. Held apart from the sink until `parse_ir` finishes, because a parser forked for parallel parsing cannot see what its siblings already reported.
    dialect_warnings: Vec<(String, Diagnostic)>,
}

#[derive(Clone, Debug)]
struct NodeView<'a> {
    doc_id: DocId,
    pointer: String,
    value: &'a Value,
}

/// One `parameters` array split by kind: a querystring parameter has no `(name, in)` wire key, so it is merged and validated apart from the others.
#[derive(Default)]
struct ParsedParameters {
    parameters: Vec<Param>,
    querystrings: Vec<QuerystringParam>,
}

/// What a `content` map belongs to: a request body or response, whose sequential media types stream their items, or a parameter, header or querystring, whose content is read as one value.
#[derive(Clone, Copy)]
enum ContentOwner {
    Payload,
    WholeValue,
}

/// What `parse_media_object_schema` reads from a Media Type Object.
struct MediaObjectSchema {
    schema: SchemaNode,
    schema_present: bool,
    sequence: Option<Sequence>,
}

/// The Encoding Objects a Media Type Object applies, by name and by position.
#[derive(Default)]
struct MediaEncodings {
    by_name: Vec<(String, EncodingObject)>,
    by_position: Vec<EncodingObject>,
    item: Option<Box<EncodingObject>>,
}

/// What kind of content an Encoding Object's entries encode, which decides whether their RFC 6570 fields apply (OAS 3.2 §4.15.1.2).
#[derive(Clone, Copy, PartialEq)]
enum EncodingParent {
    /// Form fields: urlencoded content, or `multipart/form-data` by name or by position. RFC 6570 fields apply there and make `contentType` ignored. Every by-name map is read this way, as before OpenAPI 3.2.
    FormFields,
    /// The unnamed parts of a multipart media type other than form data, encoded by position, where RFC 6570 fields do not apply.
    UnnamedParts,
}

/// Why the fields an Encoding Object nests do not apply to it.
#[derive(Clone, Copy)]
enum NestedEncodingsIgnored {
    /// The document is older than OpenAPI 3.2.
    BeforeV3_2,
    /// The Encoding Object is in parameter, header or querystring content.
    WholeValue,
    /// The part's own RFC 6570 fields make its `contentType` ignored.
    ContentTypeIgnored,
    /// The part's `contentType` admits no multipart media type.
    NotMultipart,
}

/// The fields an OpenAPI 3.2 Encoding Object nests (§4.15.1.1), in the order they are read.
const NESTED_ENCODING_FIELDS: [&str; 3] = ["encoding", "prefixEncoding", "itemEncoding"];

/// The OpenAPI 3.2 positional encoding fields of a Media Type Object or an Encoding Object (§4.14.5.2).
const POSITIONAL_ENCODING_FIELDS: [&str; 2] = ["prefixEncoding", "itemEncoding"];

/// The canonical essences of an Encoding Object `contentType` list, skipping values that do not parse.
fn content_type_essences(content_type: Option<&[String]>) -> impl Iterator<Item = String> + '_ {
    content_type
        .unwrap_or_default()
        .iter()
        .filter_map(|value| crate::media::canonical_encoding_content_type(value).ok())
        .map(|parsed| crate::media::media_essence(&parsed.full).to_owned())
}

/// Whether a media type or range can match a multipart media type.
fn admits_multipart(essence: &str) -> bool {
    essence == "*/*" || essence.starts_with("multipart/")
}

/// The OpenAPI 3.2 sequential media types (§4.14.3.1), by the framing of their items.
#[derive(Clone, Copy)]
enum SequentialEssence {
    JsonLines,
    JsonSeq,
    EventStream,
    /// A `multipart/*` media type with `itemSchema`, whose parts are the items (§4.14.3.1.1, §4.14.5.2); never derived from the essence alone.
    Multipart,
}

/// The framing of a canonical essence an OpenAPI 3.2 document declares, or `None` when it is not sequential by its essence alone. The specification also lists `multipart/mixed`, and a `multipart/*` media type is streamed only where it declares `itemSchema`, which `parse_media_object_schema` decides.
fn sequential_essence(essence: &str) -> Option<SequentialEssence> {
    match essence {
        "application/jsonl" | "application/x-ndjson" => Some(SequentialEssence::JsonLines),
        "text/event-stream" => Some(SequentialEssence::EventStream),
        _ if essence == "application/json-seq"
            || essence
                .split_once('/')
                .is_some_and(|(_, subtype)| subtype.ends_with("+json-seq")) =>
        {
            Some(SequentialEssence::JsonSeq)
        }
        _ => None,
    }
}

/// Whether an OpenAPI 3.2 request-body or response Media Type Object is a stream of multipart parts: one concrete `multipart/*` media type with `itemSchema` (§4.14.3.1.1). A range such as `multipart/*` names no one media type to frame and keeps `itemSchema` ignored.
fn streams_multipart_parts(essence: &str, media: &Value) -> bool {
    essence.starts_with("multipart/")
        && essence != "multipart/*"
        && media.get("itemSchema").is_some()
}

/// Whether a raw schema object's own keywords decide whether it is an array, so a `$ref` beside them is not followed to decide it.
fn declares_array_shape(object: &Map<String, Value>) -> bool {
    ["type", "items", "prefixItems"]
        .iter()
        .any(|keyword| object.contains_key(*keyword))
}

/// Whether a raw schema object describes an array: `type: array`, a `type` list naming `array`, or an `items` or `prefixItems` keyword.
fn is_array_schema(object: &Map<String, Value>) -> bool {
    object.contains_key("items")
        || object.contains_key("prefixItems")
        || match object.get("type") {
            Some(Value::String(ty)) => ty == "array",
            Some(Value::Array(types)) => types.iter().any(|ty| ty == "array"),
            _ => false,
        }
}

/// Keywords that describe a value without constraining it: JSON Schema 2020-12's meta-data vocabulary, `$comment`, and OpenAPI's `example` and `externalDocs`.
const ANNOTATION_KEYWORDS: [&str; 10] = [
    "title",
    "description",
    "default",
    "deprecated",
    "readOnly",
    "writeOnly",
    "examples",
    "example",
    "$comment",
    "externalDocs",
];

/// Whether a raw schema object carries nothing but annotations and `x-` extensions, and so admits every value as `{}` does.
fn is_annotation_only(object: &Map<String, Value>) -> bool {
    object.keys().all(|key| is_annotation_key(key))
}

fn is_annotation_key(key: &str) -> bool {
    key.starts_with("x-") || ANNOTATION_KEYWORDS.contains(&key)
}

/// How a server-sent event's `data` is read, with the raw `contentSchema` of JSON data.
enum SseDataSchema<'graph> {
    Json(Option<NodeView<'graph>>),
    Text,
}

enum ContentSchema {
    NotDeclared,
    Empty,
    Parsed {
        media_type: String,
        schema: Box<SchemaNode>,
    },
    Invalid,
}

#[derive(Clone, Debug)]
struct ParsedFinite {
    declared: bool,
    enum_values: Option<Vec<Value>>,
    const_value: Option<Value>,
}

impl ParsedFinite {
    fn from_object(object: &Map<String, Value>, version: OasVersion) -> Self {
        Self {
            // `const` is a 3.1 keyword, so under 3.0 it declares nothing: reading it here would
            // hand the object and tuple paths a finite constraint carrying no values, which
            // asserts a restriction the document did not make in a dialect that cannot express it.
            declared: object.contains_key("enum")
                || (version >= OasVersion::V3_1 && object.contains_key("const")),
            enum_values: object.get("enum").and_then(Value::as_array).cloned(),
            const_value: (version >= OasVersion::V3_1)
                .then(|| object.get("const").cloned())
                .flatten(),
        }
    }

    fn for_primitive(&self, ty: PrimitiveType) -> Option<Self> {
        let enum_values = self.enum_values.as_ref().map(|values| {
            values
                .iter()
                .filter(|value| value_matches_primitive(value, ty))
                .cloned()
                .collect::<Vec<_>>()
        });
        if enum_values.as_ref().is_some_and(Vec::is_empty)
            || self
                .const_value
                .as_ref()
                .is_some_and(|value| !value_matches_primitive(value, ty))
        {
            return None;
        }
        Some(Self {
            declared: self.declared,
            enum_values,
            const_value: self.const_value.clone(),
        })
    }
}

struct DomainFilter {
    finite: ParsedFinite,
    unsatisfiable: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DeclaredType {
    String,
    Number,
    Integer,
    Boolean,
    Null,
    Object,
    Array,
}

impl DeclaredType {
    fn from_name(name: &str) -> Option<Self> {
        match name {
            "string" => Some(Self::String),
            "number" => Some(Self::Number),
            "integer" => Some(Self::Integer),
            "boolean" => Some(Self::Boolean),
            "null" => Some(Self::Null),
            "object" => Some(Self::Object),
            "array" => Some(Self::Array),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct RefChainMember {
    doc_index: usize,
    pointer: String,
}

#[derive(Debug, Eq, PartialEq)]
enum RefChainError {
    Resolution(Box<Diagnostic>),
    Cycle(Vec<String>),
    Budget(Vec<String>),
}

enum RefChainStep<T> {
    Done,
    Next { member: RefChainMember, node: T },
    Fail(Box<Diagnostic>),
}

fn follow_ref_chain<'graph>(
    start: NodeView<'graph>,
    budget: u64,
    resolve_fn: &mut dyn FnMut(&NodeView<'graph>) -> RefChainStep<NodeView<'graph>>,
) -> Result<NodeView<'graph>, RefChainError> {
    let mut current = start;
    let mut visited = HashSet::new();
    let mut chain = Vec::new();
    let mut hops = 0_u64;
    loop {
        match resolve_fn(&current) {
            RefChainStep::Done => return Ok(current),
            RefChainStep::Fail(diagnostic) => return Err(RefChainError::Resolution(diagnostic)),
            RefChainStep::Next { member, node } => {
                chain.push(member.pointer.clone());
                if !visited.insert(member) {
                    return Err(RefChainError::Cycle(chain));
                }
                hops = hops.saturating_add(1);
                if hops > budget {
                    return Err(RefChainError::Budget(chain));
                }
                current = node;
            }
        }
    }
}

/// Maps a reference-chain failure onto the diagnostic pushed at the referencing site. Mid-chain
/// resolution failures pass their own diagnostic through untouched; cycle and budget failures
/// name the chain so the offending hop sequence is visible.
fn ref_chain_failure_diagnostic(
    kind: &str,
    max_ref_depth: u64,
    source_id: &str,
    pointer: &str,
    error: RefChainError,
) -> Diagnostic {
    match error {
        RefChainError::Resolution(diagnostic) => *diagnostic,
        RefChainError::Cycle(chain) => Diagnostic::input(
            CODE_REF_CYCLE,
            format!(
                "{kind} reference chain contains a cycle: {}",
                chain.join(" -> ")
            ),
        )
        .with_source(source_id)
        .with_json_pointer(pointer),
        RefChainError::Budget(chain) => Diagnostic::input(
            CODE_REF_DEPTH,
            format!(
                "{kind} reference chain exceeds maxRefDepth {max_ref_depth}: {}",
                chain.join(" -> ")
            ),
        )
        .with_source(source_id)
        .with_json_pointer(pointer),
    }
}

const fn should_materialize_external_schemas(
    document_count: usize,
    entry_defs_referenced: bool,
) -> bool {
    document_count > 1 || entry_defs_referenced
}

impl<'graph, 'sink> Parser<'graph, 'sink> {
    fn new(
        graph: &'graph DocumentGraph,
        version: OasVersion,
        sink: &'sink mut DiagnosticSink,
    ) -> Self {
        Self {
            graph,
            version,
            sink,
            entry_defs_referenced: false,
            held_diagnostics: Vec::new(),
            admits_no_instance: false,
            dialect_warnings: Vec::new(),
        }
    }

    fn parse_ir(&mut self) -> Ir {
        let entry = self.graph.entry();
        let root = NodeView {
            doc_id: entry.id,
            pointer: String::new(),
            value: &entry.value,
        };
        let default_root_server = ServerEntry {
            url: "/".to_owned(),
            variables: Vec::new(),
            source: self.source(root.doc_id, &root.pointer),
        };
        let root_servers = match root.value.get("servers") {
            Some(Value::Array(servers)) if servers.is_empty() => {
                vec![default_root_server]
            }
            None => {
                vec![default_root_server]
            }
            Some(value) => self.parse_servers(NodeView {
                doc_id: root.doc_id,
                pointer: "/servers".to_owned(),
                value,
            }),
        };
        let mut root_security = root.value.get("security").map_or_else(Vec::new, |value| {
            self.parse_security_requirements(NodeView {
                doc_id: root.doc_id,
                pointer: "/security".to_owned(),
                value,
            })
        });
        self.diagnose_document_dialects();
        self.diagnose_older_tag_fields(&root);
        let mut security_schemes = self.parse_security_schemes(&root);
        let mut webhooks = self.parse_webhooks(&root);
        let mut operations = self.parse_operations(root.clone());
        if self.version >= OasVersion::V3_2 {
            let documents = self
                .graph
                .documents()
                .iter()
                .map(|document| (document.source_id.as_str(), document.id))
                .collect::<HashMap<_, _>>();
            let mut sites = vec![(root.doc_id, String::new(), &mut root_security)];
            collect_security_sites(&documents, &mut operations, &mut sites);
            for webhook in &mut webhooks {
                collect_security_sites(&documents, &mut webhook.operations, &mut sites);
            }
            self.resolve_security_requirement_uris(&root, &mut sites, &mut security_schemes);
        }
        let mut schemas = self.parse_named_schemas(root);
        self.materialize_external_schemas(&mut schemas, &operations, &webhooks);
        self.report_held_diagnostics();
        self.sink.extend(
            std::mem::take(&mut self.dialect_warnings)
                .into_iter()
                .map(|(_, warning)| warning),
        );
        Ir {
            operations,
            webhooks,
            schemas,
            root_servers,
            root_security,
            security_schemes,
            removed: RemovedDeclarations::default(),
            version: self.version,
        }
    }

    /// Lowers external-file schema definitions reached through `$ref` into
    /// `NamedSchema` entries so they receive component types ("local
    /// or external references").
    ///
    /// The entry document's `components.schemas` are already lowered; a `$ref`
    /// into another file resolves to that file's `source_id` + pointer but has
    /// no matching `NamedSchema`, so emission's `schema_target` lookup fails.
    /// This walks references transitively (cross-file cycles included) and
    /// materializes every reachable external target. Discovered schemas are
    /// appended in `(source_id, json_pointer)` order so double-generation is
    /// byte-identical regardless of reference traversal order.
    fn materialize_external_schemas(
        &mut self,
        schemas: &mut Vec<NamedSchema>,
        operations: &[Operation],
        webhooks: &[Webhook],
    ) {
        // Most single-document inputs only reference components, which are already materialized.
        // Avoid walking the IR unless another document or an entry non-component target requires it.
        if !should_materialize_external_schemas(
            self.graph.documents().len(),
            self.entry_defs_referenced,
        ) {
            return;
        }
        let entry_source = self.source_id(self.graph.entry().id).to_owned();
        // Index documents by source id once so the worklist reverses each ref
        // target to its document by lookup instead of a linear scan per ref.
        let documents_by_source: HashMap<&str, DocId> = self
            .graph
            .documents()
            .iter()
            .map(|document| (document.source_id.as_str(), document.id))
            .collect();
        let mut materialized: HashSet<(String, String)> = schemas
            .iter()
            .map(|schema| {
                (
                    schema.source.source_id.clone(),
                    schema.source.json_pointer.clone(),
                )
            })
            .collect();

        let mut queue: Vec<(SchemaRef, RefOrigin)> = Vec::new();
        for schema in schemas.iter() {
            collect_schema_refs(&schema.schema, &mut queue);
        }
        for operation in operations {
            collect_operation_refs(operation, &mut queue);
        }
        for webhook in webhooks {
            for operation in &webhook.operations {
                collect_operation_refs(operation, &mut queue);
            }
        }

        let mut discovered = Vec::new();
        let mut cursor = 0;
        while cursor < queue.len() {
            let index = cursor;
            cursor += 1;
            // A root component of the entry document is already a named schema; anything deeper
            // under `components/schemas` is an inline schema that still needs materializing.
            if queue[index].0.source_id == entry_source
                && is_root_component_pointer(&queue[index].0.json_pointer)
            {
                continue;
            }
            let (key, origin) = {
                let (target, origin) = &queue[index];
                (
                    (target.source_id.clone(), target.json_pointer.clone()),
                    *origin,
                )
            };
            if materialized.contains(&key) {
                continue;
            }
            let node = documents_by_source
                .get(key.0.as_str())
                .and_then(|&doc_id| self.graph.node_at(doc_id, &key.1));
            let Some(node) = node else {
                // A mapping value written as a component name stands for that component whether or not the document declares one, so it can name nothing.
                // Emission reports the dangling entry (OASTS4204) and drops its tag, so there is nothing to materialize here and nothing to say twice.
                // A `$ref` reaching this arm would mean the loader let an unresolved target through, which is why the assert stays.
                debug_assert_eq!(
                    origin,
                    RefOrigin::DiscriminatorMapping,
                    "the loader validated every reference target before parsing"
                );
                continue;
            };
            let doc_id = node.doc_id;
            let document_stem = self
                .graph
                .document(doc_id)
                .and_then(|document| document.location.file_stem())
                .unwrap_or_default();
            let name = external_schema_name(&key.1, document_stem);
            let source = self.source(doc_id, &key.1);
            let view = NodeView {
                doc_id,
                pointer: key.1.clone(),
                value: node.value,
            };
            // Mark before parsing so a cross-file cycle terminates.
            materialized.insert(key);
            let schema = self.parse_schema(view);
            collect_schema_refs(&schema, &mut queue);
            discovered.push(NamedSchema {
                name,
                schema,
                source,
            });
        }

        discovered.sort_by(|left, right| {
            (&left.source.source_id, &left.source.json_pointer)
                .cmp(&(&right.source.source_id, &right.source.json_pointer))
        });
        schemas.extend(discovered);
    }

    fn parse_named_schemas(&mut self, root: NodeView<'graph>) -> Vec<NamedSchema> {
        let Some(schemas) = root
            .value
            .get("components")
            .and_then(|value| value.get("schemas"))
        else {
            return Vec::new();
        };
        let pointer = "/components/schemas";
        let Some(object) = schemas.as_object() else {
            self.shape_error(root.doc_id, pointer, "components.schemas must be an object");
            return Vec::new();
        };
        if rayon::current_num_threads() == 1 || object.len() < PARALLEL_PARSE_MIN_ITEMS {
            return object
                .iter()
                .map(|(name, value)| self.parse_named_schema(root.doc_id, pointer, name, value))
                .collect();
        }
        let parsed = object
            .iter()
            .collect::<Vec<_>>()
            .into_par_iter()
            .map(|(name, value)| {
                let mut sink = DiagnosticSink::new();
                let mut parser = Parser::new(self.graph, self.version, &mut sink);
                let schema = parser.parse_named_schema(root.doc_id, pointer, name, value);
                let entry_defs_referenced = parser.entry_defs_referenced;
                let dialect_warnings = std::mem::take(&mut parser.dialect_warnings);
                (
                    schema,
                    sink.into_vec(),
                    entry_defs_referenced,
                    dialect_warnings,
                )
            })
            .collect::<Vec<_>>();
        let mut schemas = Vec::with_capacity(parsed.len());
        for (schema, diagnostics, entry_defs_referenced, dialect_warnings) in parsed {
            schemas.push(schema);
            self.sink.extend(diagnostics);
            self.entry_defs_referenced |= entry_defs_referenced;
            self.adopt_dialect_warnings(dialect_warnings);
        }
        schemas
    }

    #[inline]
    fn parse_named_schema(
        &mut self,
        doc_id: DocId,
        parent_pointer: &str,
        name: &str,
        value: &'graph Value,
    ) -> NamedSchema {
        let schema_pointer = append_pointer(parent_pointer, name);
        let source = self.source(doc_id, &schema_pointer);
        NamedSchema {
            name: name.to_owned(),
            schema: self.parse_schema(NodeView {
                doc_id,
                pointer: schema_pointer,
                value,
            }),
            source,
        }
    }

    fn parse_operations(&mut self, root: NodeView<'graph>) -> Vec<Operation> {
        let Some(paths) = root.value.get("paths") else {
            return Vec::new();
        };
        let Some(paths) = paths.as_object() else {
            self.shape_error(root.doc_id, "/paths", "paths must be an object");
            return Vec::new();
        };
        if rayon::current_num_threads() == 1 || paths.len() < PARALLEL_PARSE_MIN_ITEMS {
            let mut operations = Vec::new();
            for (path, raw_path_item) in paths {
                if !path.starts_with("x-") {
                    operations.extend(self.parse_path_operations(root.doc_id, path, raw_path_item));
                }
            }
            return operations;
        }
        let parsed = paths
            .iter()
            .filter(|(path, _)| !path.starts_with("x-"))
            .collect::<Vec<_>>()
            .into_par_iter()
            .map(|(path, raw_path_item)| {
                let mut sink = DiagnosticSink::new();
                let mut parser = Parser::new(self.graph, self.version, &mut sink);
                let operations = parser.parse_path_operations(root.doc_id, path, raw_path_item);
                let entry_defs_referenced = parser.entry_defs_referenced;
                let held_diagnostics = std::mem::take(&mut parser.held_diagnostics);
                let dialect_warnings = std::mem::take(&mut parser.dialect_warnings);
                (
                    operations,
                    sink.into_vec(),
                    entry_defs_referenced,
                    held_diagnostics,
                    dialect_warnings,
                )
            })
            .collect::<Vec<_>>();
        let mut operations = Vec::new();
        for (
            mut path_operations,
            diagnostics,
            entry_defs_referenced,
            held_diagnostics,
            dialect_warnings,
        ) in parsed
        {
            operations.append(&mut path_operations);
            self.sink.extend(diagnostics);
            self.entry_defs_referenced |= entry_defs_referenced;
            self.held_diagnostics.extend(held_diagnostics);
            self.adopt_dialect_warnings(dialect_warnings);
        }
        operations
    }

    #[inline]
    fn parse_path_operations(
        &mut self,
        doc_id: DocId,
        path: &str,
        raw_path_item: &'graph Value,
    ) -> Vec<Operation> {
        let path_node = NodeView {
            doc_id,
            pointer: append_pointer("/paths", path),
            value: raw_path_item,
        };
        self.parse_path_item_operations(path_node, Some(path))
    }

    fn parse_webhooks(&mut self, root: &NodeView<'graph>) -> Vec<Webhook> {
        let Some(value) = root.value.get("webhooks") else {
            return Vec::new();
        };
        if self.version == OasVersion::V3_0 {
            self.sink.push(self.warning_diagnostic(
                CODE_WEBHOOKS_VERSION,
                root.doc_id,
                "/webhooks",
                "top-level 'webhooks' requires OpenAPI 3.1 and is ignored",
            ));
            return Vec::new();
        }
        let Some(webhooks) = value.as_object() else {
            self.shape_error(root.doc_id, "/webhooks", "webhooks must be an object");
            return Vec::new();
        };
        webhooks
            .iter()
            .filter_map(|(name, value)| {
                if name.starts_with("x-") {
                    return None;
                }
                let pointer = append_pointer("/webhooks", name);
                let path_item = self.resolve_object(
                    NodeView {
                        doc_id: root.doc_id,
                        pointer,
                        value,
                    },
                    "webhook path item",
                )?;
                Some(Webhook {
                    name: name.clone(),
                    operations: self.parse_path_item_operations(path_item.clone(), None),
                    source: self.source(path_item.doc_id, &path_item.pointer),
                })
            })
            .collect()
    }

    fn parse_path_item_operations(
        &mut self,
        path_item: NodeView<'graph>,
        path_context: Option<&str>,
    ) -> Vec<Operation> {
        let Some(path_item) = self.resolve_object(path_item, "path item") else {
            return Vec::new();
        };
        let path_parameters =
            path_item
                .value
                .get("parameters")
                .map_or_else(ParsedParameters::default, |value| {
                    let pointer = append_pointer(&path_item.pointer, "parameters");
                    self.parse_parameters(NodeView {
                        doc_id: path_item.doc_id,
                        pointer,
                        value,
                    })
                });
        let path_servers = path_item
            .value
            .get("servers")
            .map_or_else(Vec::new, |value| {
                let pointer = append_pointer(&path_item.pointer, "servers");
                self.parse_servers(NodeView {
                    doc_id: path_item.doc_id,
                    pointer,
                    value,
                })
            });
        let context = PathItemContext {
            path: path_context,
            parameters: &path_parameters.parameters,
            querystrings: &path_parameters.querystrings,
            servers: &path_servers,
        };
        let mut operations = Vec::new();
        for method in FIXED_METHODS {
            let Some(value) = path_item.value.get(method) else {
                continue;
            };
            let pointer = append_pointer(&path_item.pointer, method);
            operations.extend(self.parse_path_item_operation(
                method,
                MethodKind::Fixed(FixedMethod::Plain),
                &context,
                NodeView {
                    doc_id: path_item.doc_id,
                    pointer,
                    value,
                },
            ));
        }
        if let Some(value) = path_item.value.get(QUERY_METHOD) {
            let pointer = append_pointer(&path_item.pointer, QUERY_METHOD);
            if self.reads_oas32_path_item_field(path_item.doc_id, &pointer, QUERY_METHOD) {
                operations.extend(self.parse_path_item_operation(
                    QUERY_METHOD,
                    MethodKind::Fixed(FixedMethod::Plain),
                    &context,
                    NodeView {
                        doc_id: path_item.doc_id,
                        pointer,
                        value,
                    },
                ));
            }
        }
        if let Some(value) = path_item.value.get("additionalOperations") {
            let node = NodeView {
                doc_id: path_item.doc_id,
                pointer: append_pointer(&path_item.pointer, "additionalOperations"),
                value,
            };
            if self.reads_oas32_path_item_field(node.doc_id, &node.pointer, "additionalOperations")
            {
                self.parse_additional_operations(&node, &context, &mut operations);
            }
        }
        crate::semantic::classify_additional_methods(&mut operations);
        operations
    }

    /// Whether a path item field OpenAPI 3.2 introduced is read: in an earlier document it is diagnosed and ignored instead.
    fn reads_oas32_path_item_field(&mut self, doc_id: DocId, pointer: &str, field: &str) -> bool {
        if self.version >= OasVersion::V3_2 {
            return true;
        }
        self.sink.push(self.unsupported_diagnostic(
            doc_id,
            pointer,
            format!("path item '{field}' requires OpenAPI 3.2 and is ignored"),
        ));
        false
    }

    /// Reads an OpenAPI 3.2 `additionalOperations` map. Each key is the method exactly as the request sends it, so a key is refused only where OpenAPI 3.2 forbids it: one that is not an RFC 9110 method token, or one a request sends as a method a fixed field defines (see [`additional_method_rejection`]).
    /// A key Fetch refuses to send (`CONNECT`, `TRACK`) is an operation like the fixed `trace`, and so is a key that differs only by case from a sibling or from a fixed method (`patch` beside the fixed `patch`); the artifacts that cannot serve one say so themselves.
    fn parse_additional_operations(
        &mut self,
        node: &NodeView<'graph>,
        context: &PathItemContext<'_>,
        operations: &mut Vec<Operation>,
    ) {
        let Some(map) = node.value.as_object() else {
            self.shape_error(
                node.doc_id,
                &node.pointer,
                "additionalOperations must be an object",
            );
            return;
        };
        for (key, value) in map {
            let pointer = append_pointer(&node.pointer, key);
            if let Some(reason) = additional_method_rejection(key) {
                self.sink.push(self.input_diagnostic(
                    CODE_ADDITIONAL_METHOD,
                    node.doc_id,
                    &pointer,
                    format!("additionalOperations key '{key}' {reason}"),
                ));
                continue;
            }
            operations.extend(self.parse_path_item_operation(
                key,
                MethodKind::Additional(AdditionalMethod::Plain),
                context,
                NodeView {
                    doc_id: node.doc_id,
                    pointer,
                    value,
                },
            ));
        }
    }

    /// One operation under a path item, whichever field declared it.
    fn parse_path_item_operation(
        &mut self,
        method: &str,
        method_kind: MethodKind,
        context: &PathItemContext<'_>,
        operation_node: NodeView<'graph>,
    ) -> Option<Operation> {
        let Some(operation_object) = operation_node.value.as_object() else {
            self.shape_error(
                operation_node.doc_id,
                &operation_node.pointer,
                "operation must be an object",
            );
            return None;
        };
        if operation_object.contains_key("$ref") {
            self.sink.push(self.input_diagnostic(
                CODE_OPERATION_REF,
                operation_node.doc_id,
                &operation_node.pointer,
                "OpenAPI defines '$ref' on a Path Item Object but not on an Operation Object; bundle the document before compiling, or place '$ref' on the whole path item when its target is a Path Item Object",
            ));
            return None;
        }
        Some(self.parse_operation(
            method,
            method_kind,
            context,
            operation_node,
            operation_object,
        ))
    }

    fn parse_operation(
        &mut self,
        method: &str,
        method_kind: MethodKind,
        context: &PathItemContext<'_>,
        node: NodeView<'graph>,
        object: &'graph Map<String, Value>,
    ) -> Operation {
        let PathItemContext {
            path: path_context,
            parameters: path_parameters,
            querystrings: path_querystrings,
            servers: path_servers,
        } = *context;
        let operation_parameters =
            object
                .get("parameters")
                .map_or_else(ParsedParameters::default, |value| {
                    let pointer = append_pointer(&node.pointer, "parameters");
                    self.parse_parameters(NodeView {
                        doc_id: node.doc_id,
                        pointer,
                        value,
                    })
                });
        let parameters = merge_parameters(path_parameters, operation_parameters.parameters);
        let querystring = self.merge_querystrings(
            path_querystrings,
            operation_parameters.querystrings,
            &parameters,
        );
        let path_template = path_context.map_or_else(Vec::new, parse_path_template);
        if let Some(path) = path_context {
            self.validate_path_parameters(path, &path_template, &parameters, &node);
        }
        let request_body = object.get("requestBody").and_then(|value| {
            let pointer = append_pointer(&node.pointer, "requestBody");
            self.parse_body(NodeView {
                doc_id: node.doc_id,
                pointer,
                value,
            })
        });
        let responses = match object.get("responses") {
            None => {
                if self.version == OasVersion::V3_0 {
                    self.shape_error(node.doc_id, &node.pointer, "operation is missing responses");
                }
                Vec::new()
            }
            Some(value) => {
                let pointer = append_pointer(&node.pointer, "responses");
                self.parse_responses(NodeView {
                    doc_id: node.doc_id,
                    pointer,
                    value,
                })
            }
        };
        let servers = object.get("servers").map_or_else(
            || path_servers.to_vec(),
            |value| {
                let pointer = append_pointer(&node.pointer, "servers");
                self.parse_servers(NodeView {
                    doc_id: node.doc_id,
                    pointer,
                    value,
                })
            },
        );
        let security = object.get("security").map(|value| {
            let pointer = append_pointer(&node.pointer, "security");
            self.parse_security_requirements(NodeView {
                doc_id: node.doc_id,
                pointer,
                value,
            })
        });
        let callbacks = object.get("callbacks").map_or_else(Vec::new, |value| {
            let pointer = append_pointer(&node.pointer, "callbacks");
            self.parse_callbacks(NodeView {
                doc_id: node.doc_id,
                pointer,
                value,
            })
        });
        Operation {
            method: method.to_owned(),
            method_kind,
            path_template,
            tags: string_array_field(object, "tags"),
            path: path_context.map(str::to_owned),
            operation_id: string_field(object, "operationId"),
            summary: string_field(object, "summary"),
            description: string_field(object, "description"),
            deprecated: bool_field(object, "deprecated"),
            external_docs: self.parse_external_docs(&node, object.get("externalDocs")),
            parameters,
            querystring,
            request_body,
            responses,
            callbacks,
            servers,
            security,
            source: self.source(node.doc_id, &node.pointer),
        }
    }

    /// The operation's one querystring parameter after path-item merging, where an operation-level querystring of the same name overrides the path item's as any other parameter does. OAS 3.2 §4.12.1 allows at most one, and none beside an `in: query` parameter, so either conflict is an error and leaves the operation without a querystring.
    fn merge_querystrings(
        &mut self,
        path_querystrings: &[QuerystringParam],
        operation_querystrings: Vec<QuerystringParam>,
        parameters: &[Param],
    ) -> Option<QuerystringParam> {
        let mut merged: Vec<QuerystringParam> = path_querystrings
            .iter()
            .filter(|inherited| {
                !operation_querystrings
                    .iter()
                    .any(|declared| declared.name == inherited.name)
            })
            .cloned()
            .collect();
        merged.extend(operation_querystrings);
        let querystring = merged.pop()?;
        if let Some(first) = merged.first() {
            self.sink.push(source_input_diagnostic(
                CODE_QUERYSTRING_CONFLICT,
                &querystring.source,
                format!(
                    "querystring parameter '{}' is the operation's second, after '{}'; OpenAPI 3.2 allows one querystring parameter per operation",
                    querystring.name, first.name
                ),
            ));
            return None;
        }
        if let Some(query) = parameters
            .iter()
            .find(|parameter| parameter.location == ParamLocation::Query)
        {
            self.sink.push(source_input_diagnostic(
                CODE_QUERYSTRING_CONFLICT,
                &query.source,
                format!(
                    "query parameter '{}' cannot be used with querystring parameter '{}', which carries the whole query string",
                    query.name, querystring.name
                ),
            ));
            return None;
        }
        Some(querystring)
    }

    fn parse_callbacks(&mut self, node: NodeView<'graph>) -> Vec<Callback> {
        let Some(callbacks) = node.value.as_object() else {
            self.shape_error(node.doc_id, &node.pointer, "callbacks must be an object");
            return Vec::new();
        };
        callbacks
            .iter()
            .filter_map(|(name, value)| {
                let pointer = append_pointer(&node.pointer, name);
                let callback_node = self.resolve_object(
                    NodeView {
                        doc_id: node.doc_id,
                        pointer,
                        value,
                    },
                    "callback",
                )?;
                let callback = callback_node.value.as_object()?;
                let expressions = callback
                    .iter()
                    .filter_map(|(expression, value)| {
                        if expression.starts_with("x-") {
                            return None;
                        }
                        let pointer = append_pointer(&callback_node.pointer, expression);
                        let path_item = NodeView {
                            doc_id: callback_node.doc_id,
                            pointer,
                            value,
                        };
                        let source = self.source(path_item.doc_id, &path_item.pointer);
                        Some(CallbackExpression {
                            expression: expression.clone(),
                            operations: self.parse_path_item_operations(path_item, None),
                            source,
                        })
                    })
                    .collect();
                Some(Callback {
                    name: name.clone(),
                    expressions,
                    source: self.source(callback_node.doc_id, &callback_node.pointer),
                })
            })
            .collect()
    }

    fn parse_external_docs(
        &mut self,
        parent: &NodeView<'graph>,
        value: Option<&Value>,
    ) -> Option<(String, Option<String>)> {
        let value = value?;
        let pointer = append_pointer(&parent.pointer, "externalDocs");
        let Some(object) = value.as_object() else {
            self.shape_error(parent.doc_id, &pointer, "externalDocs must be an object");
            return None;
        };
        let Some(url) = object.get("url").and_then(Value::as_str) else {
            self.shape_error(parent.doc_id, &pointer, "externalDocs.url must be a string");
            return None;
        };
        Some((url.to_owned(), string_field(object, "description")))
    }

    fn parse_parameters(&mut self, node: NodeView<'graph>) -> ParsedParameters {
        let mut parsed = ParsedParameters::default();
        let Some(values) = node.value.as_array() else {
            self.shape_error(node.doc_id, &node.pointer, "parameters must be an array");
            return parsed;
        };
        for (index, value) in values.iter().enumerate() {
            let pointer = append_pointer_index(&node.pointer, index);
            self.parse_parameter(
                NodeView {
                    doc_id: node.doc_id,
                    pointer,
                    value,
                },
                &mut parsed,
            );
        }
        parsed
    }

    /// Parses one parameter into `parsed`, or reports why it is dropped.
    fn parse_parameter(
        &mut self,
        node: NodeView<'graph>,
        parsed: &mut ParsedParameters,
    ) -> Option<()> {
        let node = self.resolve_object(node, "parameter")?;
        let object = node.value.as_object()?;
        let Some(name) = object.get("name").and_then(Value::as_str) else {
            self.shape_error(
                node.doc_id,
                &node.pointer,
                "parameter.name must be a string",
            );
            return None;
        };
        let location = match object.get("in").and_then(Value::as_str) {
            Some("path") => ParamLocation::Path,
            Some("query") => ParamLocation::Query,
            Some("header") => ParamLocation::Header,
            Some("cookie") => ParamLocation::Cookie,
            Some("querystring") if self.version >= OasVersion::V3_2 => {
                let querystring = self.parse_querystring(&node, object, name)?;
                parsed.querystrings.push(querystring);
                return Some(());
            }
            _ => {
                self.shape_error(
                    node.doc_id,
                    &node.pointer,
                    "parameter.in must be path, query, header, or cookie",
                );
                return None;
            }
        };
        if location == ParamLocation::Header
            && ["accept", "content-type", "authorization"]
                .iter()
                .any(|reserved| name.eq_ignore_ascii_case(reserved))
        {
            self.sink.push(self.warning_diagnostic(
                CODE_RESERVED_HEADER_PARAMETER,
                node.doc_id,
                &node.pointer,
                format!(
                    "header parameter '{name}' is ignored because OpenAPI reserves Accept, Content-Type, and Authorization"
                ),
            ));
            return None;
        }
        let content_declared = object.contains_key("content");
        let (schema, content_media_type) =
            match self.parse_content_schema(&node, object, "parameter") {
                ContentSchema::NotDeclared => match object.get("schema") {
                    None => {
                        let pointer = append_pointer(&node.pointer, "schema");
                        (
                            self.unsupported_schema(
                                node.doc_id,
                                &pointer,
                                "parameter content or missing schema is not supported",
                            ),
                            None,
                        )
                    }
                    Some(value) => {
                        let pointer = append_pointer(&node.pointer, "schema");
                        (
                            self.parse_schema(NodeView {
                                doc_id: node.doc_id,
                                pointer,
                                value,
                            }),
                            None,
                        )
                    }
                },
                ContentSchema::Empty => {
                    let pointer = append_pointer(&node.pointer, "schema");
                    (
                        self.unsupported_schema(
                            node.doc_id,
                            &pointer,
                            "parameter content or missing schema is not supported",
                        ),
                        None,
                    )
                }
                ContentSchema::Parsed { media_type, schema } => (*schema, Some(media_type)),
                ContentSchema::Invalid => return None,
            };
        let (style, explode, allow_reserved) = if content_declared {
            (None, None, false)
        } else {
            (
                self.parse_param_style(&node, object, "parameter"),
                object.get("explode").and_then(Value::as_bool),
                bool_field(object, "allowReserved"),
            )
        };
        parsed.parameters.push(Param {
            name: name.to_owned(),
            location,
            required: bool_field(object, "required"),
            deprecated: bool_field(object, "deprecated"),
            description: string_field(object, "description"),
            schema,
            content_media_type,
            style,
            explode,
            allow_reserved,
            source: self.source(node.doc_id, &node.pointer),
        });
        Some(())
    }

    /// An OpenAPI 3.2 `in: querystring` parameter (§4.12.1, §4.12.2.2). Its single `content` entry is parsed as a Media Type Object, `encoding` included, because an `application/x-www-form-urlencoded` querystring is encoded the way a request body of that media type is. Every violation is reported before the parameter is dropped.
    fn parse_querystring(
        &mut self,
        node: &NodeView<'graph>,
        object: &'graph Map<String, Value>,
        name: &str,
    ) -> Option<QuerystringParam> {
        let mut valid = true;
        for field in ["style", "explode", "allowReserved", "schema"] {
            if object.contains_key(field) {
                self.sink.push(self.input_diagnostic(
                    CODE_QUERYSTRING_SHAPE,
                    node.doc_id,
                    &append_pointer(&node.pointer, field),
                    format!(
                        "querystring parameter '{name}' declares {field}, which OpenAPI 3.2 forbids with in: querystring"
                    ),
                ));
                valid = false;
            }
        }
        let media = match object.get("content") {
            None => {
                self.sink.push(self.input_diagnostic(
                    CODE_QUERYSTRING_SHAPE,
                    node.doc_id,
                    &node.pointer,
                    format!("querystring parameter '{name}' must declare its value with content"),
                ));
                None
            }
            Some(value) if value.as_object().is_some_and(|content| content.len() != 1) => {
                self.sink.push(self.input_diagnostic(
                    CODE_QUERYSTRING_SHAPE,
                    node.doc_id,
                    &append_pointer(&node.pointer, "content"),
                    format!(
                        "querystring parameter '{name}' content must contain exactly one entry"
                    ),
                ));
                None
            }
            Some(value) => self
                .parse_media_types(
                    NodeView {
                        doc_id: node.doc_id,
                        pointer: append_pointer(&node.pointer, "content"),
                        value,
                    },
                    true,
                    ContentOwner::WholeValue,
                )
                .pop(),
        };
        let media = media.filter(|_| valid)?;
        Some(QuerystringParam {
            name: name.to_owned(),
            required: bool_field(object, "required"),
            deprecated: bool_field(object, "deprecated"),
            description: string_field(object, "description"),
            media,
            source: self.source(node.doc_id, &node.pointer),
        })
    }

    fn parse_content_schema(
        &mut self,
        node: &NodeView<'graph>,
        object: &'graph Map<String, Value>,
        kind: &str,
    ) -> ContentSchema {
        let Some(value) = object.get("content") else {
            return ContentSchema::NotDeclared;
        };
        let pointer = append_pointer(&node.pointer, "content");
        let Some(content) = value.as_object() else {
            self.shape_error(
                node.doc_id,
                &pointer,
                format!("{kind} content must be an object"),
            );
            return ContentSchema::Invalid;
        };
        if content.is_empty() {
            return ContentSchema::Empty;
        }
        if content.len() != 1 {
            self.shape_error(
                node.doc_id,
                &pointer,
                format!("{kind} content map must contain exactly one entry"),
            );
            return ContentSchema::Invalid;
        }
        // The empty and multi-entry cases returned above, leaving exactly one entry.
        let (raw_name, value) = content.iter().next().expect("one content entry");
        let media_pointer = append_pointer(&pointer, raw_name);
        let Some(canonical) = self.parse_content_key(node.doc_id, &media_pointer, raw_name) else {
            return ContentSchema::Invalid;
        };
        let media = self.resolve_media_type(NodeView {
            doc_id: node.doc_id,
            pointer: media_pointer,
            value,
        });
        let parse = |parser: &mut Self| {
            parser.parse_media_object_schema(&media, &canonical.essence, ContentOwner::WholeValue)
        };
        // A referenced Media Type Object is parsed once for each place that names it.
        let parsed = if std::ptr::eq(media.value, value) {
            parse(self)
        } else {
            self.parse_held(parse)
        };
        ContentSchema::Parsed {
            media_type: canonical.full,
            schema: Box::new(parsed.schema),
        }
    }

    fn parse_content_key(
        &mut self,
        doc_id: DocId,
        pointer: &str,
        raw_name: &str,
    ) -> Option<crate::media::CanonicalMedia> {
        match canonical_content_key(raw_name) {
            Ok(media) => {
                // A wildcard range that carries parameters (`text/*; q=0.5`) has no runtime match
                // tier — `selectedMediaType` admits the range and any tiers only for
                // parameter-free keys — so the branch it would form can never be selected. Drop it
                // with the same media-key warning rather than emit a dead arm. `full != essence`
                // means parameters are present; ranges are every non-`Concrete` kind.
                if media.range_kind != crate::media::MediaRangeKind::Concrete
                    && media.full != media.essence
                {
                    self.sink.push(self.warning_diagnostic(
                        CODE_MEDIA_TYPE,
                        doc_id,
                        pointer,
                        format!(
                            "content key '{raw_name}' is a media range with parameters, which has no runtime match tier; dropping it"
                        ),
                    ));
                    return None;
                }
                Some(media)
            }
            Err(()) => {
                self.sink.push(self.warning_diagnostic(
                    CODE_MEDIA_TYPE,
                    doc_id,
                    pointer,
                    format!(
                        "malformed content key '{raw_name}'; expected an RFC 9110 type/subtype media type or wildcard range"
                    ),
                ));
                None
            }
        }
    }

    fn parse_body(&mut self, node: NodeView<'graph>) -> Option<Body> {
        let node = self.resolve_object(node, "request body")?;
        let object = node.value.as_object()?;
        Some(Body {
            required: bool_field(object, "required"),
            description: string_field(object, "description"),
            media_types: object.get("content").map_or_else(Vec::new, |value| {
                let pointer = append_pointer(&node.pointer, "content");
                self.parse_media_types(
                    NodeView {
                        doc_id: node.doc_id,
                        pointer,
                        value,
                    },
                    true,
                    ContentOwner::Payload,
                )
            }),
            source: self.source(node.doc_id, &node.pointer),
        })
    }

    fn parse_responses(&mut self, node: NodeView<'graph>) -> Vec<ResponseEntry> {
        let Some(object) = node.value.as_object() else {
            self.shape_error(node.doc_id, &node.pointer, "responses must be an object");
            return Vec::new();
        };
        if object.keys().all(|key| key.starts_with("x-")) {
            self.shape_error(
                node.doc_id,
                &node.pointer,
                "responses object must declare at least one response",
            );
            return Vec::new();
        }
        // A responses object holds a handful of entries, so a linear scan beats hashing and
        // keeps `ResponseStatus` free of a `Hash` bound it needs nowhere else.
        let mut seen_statuses: Vec<ResponseStatus> = Vec::new();
        object
            .iter()
            .filter_map(|(key, value)| {
                if key.starts_with("x-") {
                    return None;
                }
                let pointer = append_pointer(&node.pointer, key);
                let status = match parse_response_status(key) {
                    Some(status) => status,
                    None => {
                        self.sink.push(
                            Diagnostic::input(
                                CODE_RESPONSE_STATUS,
                                format!(
                                    "invalid response status key '{key}'; use 'default', a three-digit code, or a range like '4XX'"
                                ),
                            )
                            .with_source(self.source_id(node.doc_id))
                            .with_json_pointer(&pointer),
                        );
                        return None;
                    }
                };
                if let ResponseStatus::Range(canonical) = &status
                    && canonical != key
                {
                    let mut diagnostic = Diagnostic::input(
                        CODE_RESPONSE_STATUS_CASE,
                        format!(
                            "response status range '{key}' is lowercase; OpenAPI specifies the uppercase wildcard, so it is read as '{canonical}'"
                        ),
                    )
                    .with_source(self.source_id(node.doc_id))
                    .with_json_pointer(&pointer);
                    diagnostic.severity = Severity::Warning;
                    self.sink.push(diagnostic);
                }
                if seen_statuses.contains(&status) {
                    self.sink.push(
                        Diagnostic::input(
                            CODE_RESPONSE_STATUS_DUPLICATE,
                            format!(
                                "response status key '{key}' names a status another key in the same responses object already declares"
                            ),
                        )
                        .with_source(self.source_id(node.doc_id))
                        .with_json_pointer(&pointer),
                    );
                    return None;
                }
                seen_statuses.push(status.clone());
                let response_node = self.resolve_object(
                    NodeView {
                        doc_id: node.doc_id,
                        pointer,
                        value,
                    },
                    "response",
                )?;
                let response = response_node.value.as_object()?;
                let description = match response.get("description") {
                    Some(Value::String(description)) => Some(description.clone()),
                    // OpenAPI 3.2 made the field optional; before it, absence is a shape error.
                    None if self.version >= OasVersion::V3_2 => None,
                    Some(_) | None => {
                        self.shape_error(
                            response_node.doc_id,
                            &response_node.pointer,
                            "response.description must be a string",
                        );
                        None
                    }
                };
                let summary = self.parse_response_summary(&response_node, response);
                Some(ResponseEntry {
                    status,
                    description,
                    summary,
                    media_types: response.get("content").map_or_else(Vec::new, |content| {
                        let content_pointer = append_pointer(&response_node.pointer, "content");
                        // OpenAPI 3.2 extends the Encoding Object to multipart and urlencoded responses; through 3.1 it applies to request bodies only.
                        self.parse_media_types(
                            NodeView {
                                doc_id: response_node.doc_id,
                                pointer: content_pointer,
                                value: content,
                            },
                            self.version >= OasVersion::V3_2,
                            ContentOwner::Payload,
                        )
                    }),
                    headers: response.get("headers").map_or_else(Vec::new, |headers| {
                        self.parse_response_headers(NodeView {
                            doc_id: response_node.doc_id,
                            pointer: append_pointer(&response_node.pointer, "headers"),
                            value: headers,
                        })
                    }),
                    links: response.get("links").map_or_else(Vec::new, |links| {
                        self.parse_links(NodeView {
                            doc_id: response_node.doc_id,
                            pointer: append_pointer(&response_node.pointer, "links"),
                            value: links,
                        })
                    }),
                    source: self.source(response_node.doc_id, &response_node.pointer),
                })
            })
            .collect()
    }

    /// The Tag Object fields OpenAPI 3.2 added: `summary`, `parent` and `kind`. Tags are not read, so in an earlier document, which does not define them, each one is only reported.
    fn diagnose_older_tag_fields(&mut self, root: &NodeView<'graph>) {
        if self.version >= OasVersion::V3_2 {
            return;
        }
        let Some(tags) = root.value.get("tags").and_then(Value::as_array) else {
            return;
        };
        for (index, tag) in tags.iter().enumerate() {
            let Some(tag) = tag.as_object() else {
                continue;
            };
            for field in ["summary", "parent", "kind"] {
                if tag.contains_key(field) {
                    let tag_pointer = append_pointer_index("/tags", index);
                    self.sink.push(self.unsupported_diagnostic(
                        root.doc_id,
                        &append_pointer(&tag_pointer, field),
                        format!("tag '{field}' requires OpenAPI 3.2 and is ignored"),
                    ));
                }
            }
        }
    }

    /// The Response Object `summary` OpenAPI 3.2 added. An earlier document does not define the field, so it is reported and ignored rather than read under a later version's meaning.
    fn parse_response_summary(
        &mut self,
        response_node: &NodeView<'graph>,
        response: &Map<String, Value>,
    ) -> Option<String> {
        let value = response.get("summary")?;
        let pointer = append_pointer(&response_node.pointer, "summary");
        if self.version < OasVersion::V3_2 {
            self.sink.push(self.unsupported_diagnostic(
                response_node.doc_id,
                &pointer,
                "response 'summary' requires OpenAPI 3.2 and is ignored",
            ));
            return None;
        }
        let Some(summary) = value.as_str() else {
            self.shape_error(
                response_node.doc_id,
                &pointer,
                "response.summary must be a string",
            );
            return None;
        };
        Some(summary.to_owned())
    }

    fn parse_response_headers(&mut self, node: NodeView<'graph>) -> Vec<(String, ResponseHeader)> {
        let Some(object) = node.value.as_object() else {
            self.shape_error(
                node.doc_id,
                &node.pointer,
                "response headers must be an object",
            );
            return Vec::new();
        };
        let mut parsed = Vec::new();
        let mut names = HashMap::new();
        for (name, value) in object {
            let pointer = append_pointer(&node.pointer, name);
            if name.eq_ignore_ascii_case("content-type") {
                self.sink.push(self.warning_diagnostic(
                    CODE_HEADER_CONTENT_TYPE,
                    node.doc_id,
                    &pointer,
                    "response header 'Content-Type' is defined by the media type and is ignored",
                ));
                continue;
            }
            let folded_name = name.to_ascii_lowercase();
            if let Some(prior) = names.get(&folded_name) {
                self.sink.push(self.input_diagnostic(
                    CODE_HEADER_DUPLICATE,
                    node.doc_id,
                    &pointer,
                    format!("response header '{name}' conflicts case-insensitively with '{prior}'"),
                ));
                continue;
            }
            names.insert(folded_name, name.clone());
            let Some(header_node) = self.resolve_object(
                NodeView {
                    doc_id: node.doc_id,
                    pointer,
                    value,
                },
                "response header",
            ) else {
                continue;
            };
            let Some(header) = header_node.value.as_object() else {
                continue;
            };
            let (schema, content_media_type) =
                match self.parse_content_schema(&header_node, header, "response header") {
                    ContentSchema::NotDeclared => {
                        let schema_pointer = append_pointer(&header_node.pointer, "schema");
                        let Some(schema) = header.get("schema") else {
                            self.unsupported_schema(
                                header_node.doc_id,
                                &schema_pointer,
                                "response header content or missing schema is not supported",
                            );
                            continue;
                        };
                        (
                            self.parse_schema(NodeView {
                                doc_id: header_node.doc_id,
                                pointer: schema_pointer,
                                value: schema,
                            }),
                            None,
                        )
                    }
                    ContentSchema::Empty => {
                        let schema_pointer = append_pointer(&header_node.pointer, "schema");
                        self.unsupported_schema(
                            header_node.doc_id,
                            &schema_pointer,
                            "response header content or missing schema is not supported",
                        );
                        continue;
                    }
                    ContentSchema::Parsed { media_type, schema } => (*schema, Some(media_type)),
                    ContentSchema::Invalid => continue,
                };
            parsed.push((
                name.clone(),
                ResponseHeader {
                    required: bool_field(header, "required"),
                    deprecated: bool_field(header, "deprecated"),
                    description: string_field(header, "description"),
                    schema,
                    content_media_type,
                    source: self.source(header_node.doc_id, &header_node.pointer),
                },
            ));
        }
        parsed
    }

    fn parse_links(&mut self, node: NodeView<'graph>) -> Vec<Link> {
        let Some(object) = node.value.as_object() else {
            self.shape_error(node.doc_id, &node.pointer, "links must be an object");
            return Vec::new();
        };
        object
            .iter()
            .filter_map(|(name, value)| {
                let pointer = append_pointer(&node.pointer, name);
                let link_node = self.resolve_object(
                    NodeView {
                        doc_id: node.doc_id,
                        pointer: pointer.clone(),
                        value,
                    },
                    "link",
                )?;
                let link = link_node.value.as_object()?;
                if let Some(server) = link.get("server").and_then(Value::as_object) {
                    self.diagnose_older_server_name(
                        link_node.doc_id,
                        &append_pointer(&link_node.pointer, "server"),
                        server,
                    );
                }
                let target = match (
                    link.get("operationId").and_then(Value::as_str),
                    link.get("operationRef").and_then(Value::as_str),
                ) {
                    (Some(_), Some(_)) => {
                        self.sink.push(self.input_diagnostic(
                            CODE_LINK_TARGET,
                            node.doc_id,
                            &pointer,
                            format!("link '{name}' declares both operationId and operationRef"),
                        ));
                        return None;
                    }
                    (None, None) => {
                        self.sink.push(self.input_diagnostic(
                            CODE_LINK_TARGET,
                            node.doc_id,
                            &pointer,
                            format!("link '{name}' declares neither operationId nor operationRef"),
                        ));
                        return None;
                    }
                    (Some(operation_id), None) => LinkTarget::OperationId(operation_id.to_owned()),
                    (None, Some(operation_ref)) => {
                        LinkTarget::OperationRef(operation_ref.to_owned())
                    }
                };
                let parameters = link
                    .get("parameters")
                    .and_then(Value::as_object)
                    .map_or_else(Vec::new, |parameters| {
                        parameters
                            .iter()
                            .map(|(name, value)| {
                                (
                                    name.clone(),
                                    value
                                        .as_str()
                                        .map_or_else(|| compact_json(value), str::to_owned),
                                )
                            })
                            .collect()
                    });
                Some(Link {
                    name: name.clone(),
                    target,
                    parameters,
                    description: string_field(link, "description"),
                    source: self.source(link_node.doc_id, &link_node.pointer),
                })
            })
            .collect()
    }

    fn parse_media_types(
        &mut self,
        node: NodeView<'graph>,
        parse_encodings: bool,
        owner: ContentOwner,
    ) -> Vec<MediaType> {
        let Some(object) = node.value.as_object() else {
            self.shape_error(node.doc_id, &node.pointer, "content must be an object");
            return Vec::new();
        };
        let mut parsed = Vec::new();
        let mut canonical_keys = HashMap::new();
        for (raw_name, value) in object {
            let pointer = append_pointer(&node.pointer, raw_name);
            // Dropped rather than fatal, because an unusable content key cannot form a branch
            // and an emptied content map degrades to the no-content branch.
            let Some(canonical) = self.parse_content_key(node.doc_id, &pointer, raw_name) else {
                continue;
            };
            let media = self.resolve_media_type(NodeView {
                doc_id: node.doc_id,
                pointer: pointer.clone(),
                value,
            });
            if let Some((first_index, first_raw_name)) = canonical_keys.get(&canonical.full) {
                parsed[*first_index] = None;
                self.sink.push(self.input_diagnostic(
                    CODE_DUPLICATE_MEDIA_TYPE,
                    node.doc_id,
                    &pointer,
                    format!(
                        "duplicate content keys '{first_raw_name}' and '{raw_name}' canonicalize to '{}'",
                        canonical.full
                    ),
                ));
                continue;
            }
            canonical_keys.insert(canonical.full.clone(), (parsed.len(), raw_name.clone()));
            let parse = |parser: &mut Self| {
                let parsed = parser.parse_media_object_schema(&media, &canonical.essence, owner);
                let encodings = parser.parse_media_encodings(
                    &media,
                    &canonical.essence,
                    parse_encodings,
                    owner,
                );
                let examples =
                    parser.media_type_examples(media.doc_id, &media.pointer, media.value);
                (parsed, encodings, examples)
            };
            // A referenced Media Type Object is parsed once for each place that names it.
            let (parsed_schema, encodings, examples) = if std::ptr::eq(media.value, value) {
                parse(self)
            } else {
                self.parse_held(parse)
            };
            parsed.push(Some(MediaType {
                essence: canonical.essence,
                full: canonical.full,
                range_kind: canonical.range_kind,
                raw_name: raw_name.clone(),
                schema: parsed_schema.schema,
                schema_present: parsed_schema.schema_present,
                examples,
                encodings: encodings.by_name,
                prefix_encodings: encodings.by_position,
                item_encoding: encodings.item,
                streaming_marked: media
                    .value
                    .get("x-oasts-streaming")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                sequence: parsed_schema.sequence,
                oas_version: self.version,
                source: self.source(node.doc_id, &pointer),
            }));
        }
        parsed.into_iter().flatten().collect()
    }

    /// The Media Type Object a `content` map value names. OpenAPI 3.2 admits a Reference Object there, typically to `components/mediaTypes`. An earlier document does not define one, so its `$ref` is reported and the value read as written, as a Media Type Object without a schema. A reference that does not resolve is reported by the loader before parsing, and is read the same way.
    fn resolve_media_type(&mut self, node: NodeView<'graph>) -> NodeView<'graph> {
        if node.value.get("$ref").and_then(Value::as_str).is_none() {
            return node;
        }
        if self.version < OasVersion::V3_2 {
            self.sink.push(self.unsupported_diagnostic(
                node.doc_id,
                &node.pointer,
                "a Reference Object as a Media Type Object requires OpenAPI 3.2; its '$ref' is ignored",
            ));
            return node;
        }
        self.resolve_object(node.clone(), "media type")
            .unwrap_or(node)
    }

    /// The schema a resolved Media Type Object gives its content, with the framing of an OpenAPI 3.2 sequential media type in a request body or response.
    /// An OpenAPI 3.2 request-body or response `multipart/*` media type with `itemSchema` is a stream of parts, each one item `itemSchema` types (§4.14.3.1.1), whatever its `schema` says (§4.14.5.3 lets either one order the parts).
    /// Every Media Type Object passes here, parameter and header content included, so this is also where positional encoding fields are reported in a document or a place they cannot apply to.
    fn parse_media_object_schema(
        &mut self,
        media: &NodeView<'graph>,
        essence: &str,
        owner: ContentOwner,
    ) -> MediaObjectSchema {
        let sequential = match owner {
            ContentOwner::Payload if self.version >= OasVersion::V3_2 => {
                sequential_essence(essence).or_else(|| {
                    streams_multipart_parts(essence, media.value)
                        .then_some(SequentialEssence::Multipart)
                })
            }
            ContentOwner::Payload | ContentOwner::WholeValue => None,
        };
        for field in POSITIONAL_ENCODING_FIELDS {
            if media.value.get(field).is_none() {
                continue;
            }
            let ignored = if self.version < OasVersion::V3_2 {
                Some((
                    CODE_UNSUPPORTED,
                    format!("media type '{field}' requires OpenAPI 3.2 and is ignored"),
                ))
            } else if matches!(owner, ContentOwner::WholeValue) {
                Some((
                    CODE_ENCODING_IGNORED,
                    format!(
                        "'{field}' does not apply to parameter, header or querystring content and is ignored"
                    ),
                ))
            } else {
                None
            };
            if let Some((code, message)) = ignored {
                self.sink.push(self.warning_diagnostic(
                    code,
                    media.doc_id,
                    &append_pointer(&media.pointer, field),
                    message,
                ));
            }
        }
        if media.value.get("itemSchema").is_some() {
            let ignored = if self.version < OasVersion::V3_2 {
                Some((
                    CODE_UNSUPPORTED,
                    "media type 'itemSchema' requires OpenAPI 3.2 and is ignored".to_owned(),
                ))
            } else if sequential.is_none() {
                Some((
                    CODE_ITEM_SCHEMA_IGNORED,
                    format!("'itemSchema' is not supported on '{essence}' and is ignored"),
                ))
            } else {
                None
            };
            if let Some((code, message)) = ignored {
                self.sink.push(self.warning_diagnostic(
                    code,
                    media.doc_id,
                    &append_pointer(&media.pointer, "itemSchema"),
                    message,
                ));
            }
        }
        let (schema, schema_present, sequence) = if let Some(framing) = sequential {
            self.parse_sequential_media(media, essence, framing)
        } else {
            let (schema, present) =
                self.parse_media_schema(media.doc_id, &media.pointer, media.value);
            (schema, present, None)
        };
        MediaObjectSchema {
            schema,
            schema_present,
            sequence,
        }
    }

    /// The per-item schema of an OpenAPI 3.2 sequential media type (§4.14.3.1.1). `itemSchema` types each item; failing that, `schema` describes the whole sequence as an array, so its `items` do. For server-sent events whose `data` the item schema declares as JSON (§4.14.4), the `contentSchema` of that `data` is the per-item schema instead, and the item schema is kept as the envelope each framed event is checked against.
    fn parse_sequential_media(
        &mut self,
        media: &NodeView<'graph>,
        essence: &str,
        framing: SequentialEssence,
    ) -> (SchemaNode, bool, Option<Sequence>) {
        let schema_pointer = append_pointer(&media.pointer, "schema");
        let whole = media.value.get("schema").map(|value| NodeView {
            doc_id: media.doc_id,
            pointer: schema_pointer.clone(),
            value,
        });
        // The whole-sequence schema is parsed wherever it is declared, so its own diagnostics stand even where it does not type the items.
        if let Some(whole) = &whole {
            self.parse_schema(whole.clone());
        }
        let item = match (media.value.get("itemSchema"), whole) {
            (Some(value), _) => {
                let node = NodeView {
                    doc_id: media.doc_id,
                    pointer: append_pointer(&media.pointer, "itemSchema"),
                    value,
                };
                Some((node.clone(), self.parse_item_schema(node)))
            }
            (None, Some(whole)) => self.array_schema_items(&whole, essence),
            (None, None) => None,
        };
        let sequence = match framing {
            SequentialEssence::JsonLines => Sequence::JsonLines,
            SequentialEssence::JsonSeq => Sequence::JsonSeq,
            SequentialEssence::Multipart => Sequence::Multipart,
            SequentialEssence::EventStream => {
                if let Some((node, envelope)) = &item
                    && let SseDataSchema::Json(content_schema) = self.sse_data_schema(node)
                {
                    let sequence = Some(Sequence::EventStream(SseData::Json {
                        envelope: Box::new(envelope.clone()),
                    }));
                    return match content_schema {
                        Some(node) => (self.parse_item_schema(node), true, sequence),
                        None => (self.any_at(media.doc_id, &schema_pointer), false, sequence),
                    };
                }
                Sequence::EventStream(SseData::Text)
            }
        };
        match item {
            Some((_, schema)) => (schema, true, Some(sequence)),
            None => (
                self.any_at(media.doc_id, &schema_pointer),
                false,
                Some(sequence),
            ),
        }
    }

    /// The `items` of a sequential media type's whole-sequence `schema`, parsed as the per-item schema, or `None` when the items are untyped. A schema that is not an array cannot type the items and is reported unless it admits everything anyway.
    fn array_schema_items(
        &mut self,
        whole: &NodeView<'graph>,
        essence: &str,
    ) -> Option<(NodeView<'graph>, SchemaNode)> {
        let array = self.follow_schema_refs(whole, declares_array_shape)?;
        if !array.value.as_object().is_some_and(is_array_schema) {
            let referenced = !std::ptr::eq(array.value, whole.value);
            // Since OpenAPI 3.1 a keyword beside `$ref` constrains as well, so a reference to a schema admitting everything still narrows when one is written beside it.
            let constrained_beside_ref = referenced
                && whole.value.as_object().is_some_and(|object| {
                    object
                        .keys()
                        .any(|key| key != "$ref" && !is_annotation_key(key))
                });
            let restrictive = constrained_beside_ref
                || match array.value {
                    Value::Bool(admits) => !*admits,
                    Value::Object(object) => !is_annotation_only(object),
                    // A value that is not a schema at all was already reported as such when it is written in place, but parsing a `$ref` does not parse its target, so one reached through a reference is reported here.
                    _ => referenced,
                };
            if restrictive {
                self.sink.push(self.warning_diagnostic(
                    CODE_SEQUENCE_SCHEMA_NOT_ARRAY,
                    whole.doc_id,
                    &whole.pointer,
                    format!(
                        "in OpenAPI 3.2, 'schema' on sequential media '{essence}' describes the whole sequence as an array, and this schema is not an array schema, so each item is untyped; declare 'itemSchema' to type each item"
                    ),
                ));
            }
            return None;
        }
        // `prefixItems` types positions rather than every item alike, so no one schema describes each item.
        if array.value.get("prefixItems").is_some() {
            return None;
        }
        let node = NodeView {
            doc_id: array.doc_id,
            pointer: append_pointer(&array.pointer, "items"),
            value: array.value.get("items")?,
        };
        Some((node.clone(), self.parse_item_schema(node)))
    }

    /// Parses a per-item schema, holding its diagnostics back for `report_held_diagnostics`.
    fn parse_item_schema(&mut self, node: NodeView<'graph>) -> SchemaNode {
        self.parse_held(|parser| parser.parse_schema(node))
    }

    /// Runs a parse of a node that may be parsed more than once, holding its diagnostics back for `report_held_diagnostics`.
    fn parse_held<T>(&mut self, parse: impl FnOnce(&mut Self) -> T) -> T {
        let reported = std::mem::take(&mut *self.sink);
        let parsed = parse(self);
        let held = std::mem::replace(&mut *self.sink, reported);
        self.held_diagnostics.extend(held.into_vec());
        parsed
    }

    /// Reports each held-back diagnostic that no other parse reported.
    fn report_held_diagnostics(&mut self) {
        let held = std::mem::take(&mut self.held_diagnostics);
        let fresh = {
            let mut seen = self
                .sink
                .as_slice()
                .iter()
                .map(Diagnostic::identity)
                .collect::<HashSet<_>>();
            held.iter()
                .map(|diagnostic| seen.insert(diagnostic.identity()))
                .collect::<Vec<_>>()
        };
        self.sink.extend(
            held.into_iter()
                .zip(fresh)
                .filter_map(|(diagnostic, fresh)| fresh.then_some(diagnostic)),
        );
    }

    /// How a server-sent event schema's `data` is read: JSON-decoded when its `properties.data` declares a JSON `contentMediaType` and no `contentEncoding`, described by that `data`'s `contentSchema` if any, and the raw field text otherwise.
    fn sse_data_schema(&self, item: &NodeView<'graph>) -> SseDataSchema<'graph> {
        let data = self
            .follow_schema_refs(item, |object| object.contains_key("properties"))
            .and_then(|event| {
                let value = event.value.get("properties")?.get("data")?;
                Some(NodeView {
                    doc_id: event.doc_id,
                    pointer: append_pointer(&append_pointer(&event.pointer, "properties"), "data"),
                    value,
                })
            });
        let Some(data) = data.filter(|data| {
            data.value.get("contentEncoding").is_none()
                && data
                    .value
                    .get("contentMediaType")
                    .and_then(Value::as_str)
                    .and_then(|media| canonical_content_key(media).ok())
                    .is_some_and(|media| crate::media::is_json(&media.essence))
        }) else {
            return SseDataSchema::Text;
        };
        SseDataSchema::Json(data.value.get("contentSchema").map(|value| NodeView {
            doc_id: data.doc_id,
            pointer: append_pointer(&data.pointer, "contentSchema"),
            value,
        }))
    }

    /// Follows a schema's `$ref` chain over the raw documents until `found` accepts an object or the chain ends, at a node that is not an object or carries no `$ref`. A dangling, cyclic or too-deep chain yields `None` without a diagnostic, because parsing the schema reports it.
    fn follow_schema_refs(
        &self,
        node: &NodeView<'graph>,
        found: impl Fn(&Map<String, Value>) -> bool,
    ) -> Option<NodeView<'graph>> {
        let mut current = node.clone();
        let mut budget = self.graph.max_ref_depth();
        loop {
            let Some(reference) = current
                .value
                .as_object()
                .filter(|object| !found(object))
                .and_then(|object| object.get("$ref"))
                .and_then(Value::as_str)
            else {
                return Some(current);
            };
            budget = budget.checked_sub(1)?;
            let target = self
                .graph
                .resolve_from(current.doc_id, &current.pointer, reference)
                .ok()?;
            current = NodeView {
                doc_id: target.doc_id,
                pointer: target.json_pointer,
                value: target.value,
            };
        }
    }

    fn any_at(&self, doc_id: DocId, pointer: &str) -> SchemaNode {
        SchemaNode::Any {
            meta: SchemaMeta {
                source: self.source(doc_id, pointer),
                ..SchemaMeta::default()
            },
        }
    }

    /// Reports each OpenAPI document's `jsonSchemaDialect`, which OpenAPI 3.0 does not define and which, from 3.1, sets the dialect of every schema in that document.
    fn diagnose_document_dialects(&mut self) {
        let graph = self.graph;
        for document in graph.documents() {
            let Some(dialect) = document
                .value
                .get("jsonSchemaDialect")
                .filter(|_| document.oas_version.is_some())
            else {
                continue;
            };
            if self.version < OasVersion::V3_1 {
                self.sink.push(self.unsupported_diagnostic(
                    document.id,
                    "/jsonSchemaDialect",
                    "'jsonSchemaDialect' requires OpenAPI 3.1 and is ignored",
                ));
            } else {
                self.diagnose_dialect(document.id, "/jsonSchemaDialect", dialect);
            }
        }
    }

    /// Reports a schema dialect the compiler does not read as its own, the first time one is seen.
    ///
    /// Nothing changes for any dialect: an unrecognized one is still read as JSON Schema 2020-12 with the OpenAPI vocabulary, and the warning says so.
    fn diagnose_dialect(&mut self, doc_id: DocId, pointer: &str, dialect: &Value) {
        if dialect.as_str().is_some_and(is_recognized_dialect) {
            return;
        }
        let written = dialect
            .as_str()
            .map_or_else(|| compact_json(dialect), str::to_owned);
        let warning = self.warning_diagnostic(
            CODE_UNRECOGNIZED_DIALECT,
            doc_id,
            pointer,
            format!(
                "schema dialect '{written}' is not one the compiler recognises; its keywords are read as JSON Schema 2020-12 with the OpenAPI vocabulary"
            ),
        );
        self.adopt_dialect_warnings(vec![(written, warning)]);
    }

    /// Keeps each warning whose dialect has not been reported yet, in the order given.
    fn adopt_dialect_warnings(&mut self, warnings: Vec<(String, Diagnostic)>) {
        for (dialect, warning) in warnings {
            if !self
                .dialect_warnings
                .iter()
                .any(|(reported, _)| *reported == dialect)
            {
                self.dialect_warnings.push((dialect, warning));
            }
        }
    }

    /// Reads a Media Type Object's examples, the shorthand `example` first and then each named one, `$ref` entries resolved.
    fn media_type_examples(
        &mut self,
        doc_id: DocId,
        pointer: &str,
        value: &'graph Value,
    ) -> Vec<(String, ExampleValue)> {
        let mut examples = Vec::new();
        if let Some(example) = value.get("example") {
            examples.push(("example".to_owned(), ExampleValue::Data(example.clone())));
        }
        let Some(named) = value.get("examples").and_then(Value::as_object) else {
            return examples;
        };
        let named_pointer = append_pointer(pointer, "examples");
        for (name, example) in named {
            // An entry that is not an object names no example, and has always been passed over rather than refused.
            if !example.is_object() {
                continue;
            }
            // A reference that cannot be resolved has already been reported by the loader or by `resolve_object`, and shows nothing.
            let resolved = self.resolve_object(
                NodeView {
                    doc_id,
                    pointer: append_pointer(&named_pointer, name),
                    value: example,
                },
                "example",
            );
            if let Some(chosen) = resolved.and_then(|resolved| self.example_value(&resolved)) {
                examples.push((name.clone(), chosen));
            }
        }
        examples
    }

    /// The one form of an Example Object the documentation shows: `dataValue`, then `serializedValue`, then `value`.
    ///
    /// The first of them present and usable is the one shown: a `serializedValue` that is not a string is reported and passed over.
    /// OpenAPI 3.2 §4.19.1 forbids `value` beside either newer field and `serializedValue` beside `externalValue`; each such pair is reported, naming the field shown and the fields ignored.
    /// Before 3.2 neither newer field exists, so only `value` is read.
    fn example_value(&mut self, example: &NodeView<'graph>) -> Option<ExampleValue> {
        let object = example.value.as_object()?;
        let data = object.get("dataValue");
        let serialized = object.get("serializedValue");
        if self.version < OasVersion::V3_2 {
            for (field, present) in [("dataValue", data), ("serializedValue", serialized)] {
                if present.is_some() {
                    self.sink.push(self.unsupported_diagnostic(
                        example.doc_id,
                        &append_pointer(&example.pointer, field),
                        format!("Example Object '{field}' requires OpenAPI 3.2 and is ignored"),
                    ));
                }
            }
            return object.get("value").cloned().map(ExampleValue::Data);
        }
        let serialized = serialized.and_then(|serialized| {
            let text = serialized.as_str();
            if text.is_none() {
                self.sink.push(self.warning_diagnostic(
                    CODE_EXAMPLE_FIELDS,
                    example.doc_id,
                    &append_pointer(&example.pointer, "serializedValue"),
                    "Example Object 'serializedValue' must be a string and is ignored",
                ));
            }
            text
        });
        let value = object.get("value");
        let shown = if data.is_some() {
            Some("dataValue")
        } else if serialized.is_some() {
            Some("serializedValue")
        } else {
            value.map(|_| "value")
        };
        let newer = ["dataValue", "serializedValue"]
            .into_iter()
            .find(|field| object.contains_key(*field));
        let forbidden = [
            newer
                .filter(|_| value.is_some())
                .map(|newer| (newer, "value")),
            (object.contains_key("serializedValue") && object.contains_key("externalValue"))
                .then_some(("serializedValue", "externalValue")),
        ];
        for (first, second) in forbidden.into_iter().flatten() {
            let outcome = match shown {
                Some(field) if field == first => {
                    format!("'{first}' is shown and '{second}' is ignored")
                }
                Some(field) if field == second => {
                    format!("'{second}' is shown and '{first}' is ignored")
                }
                Some(field) => format!("'{field}' is shown and both are ignored"),
                None => "neither is shown".to_owned(),
            };
            self.sink.push(self.warning_diagnostic(
                CODE_EXAMPLE_FIELDS,
                example.doc_id,
                &append_pointer(&example.pointer, second),
                format!("an Example Object may not carry both '{first}' and '{second}'; {outcome}"),
            ));
        }
        if let Some(data) = data {
            return Some(ExampleValue::Data(data.clone()));
        }
        if let Some(serialized) = serialized {
            return Some(ExampleValue::Serialized(serialized.to_owned()));
        }
        value.cloned().map(ExampleValue::Data)
    }

    fn parse_media_schema(
        &mut self,
        doc_id: DocId,
        pointer: &str,
        value: &'graph Value,
    ) -> (SchemaNode, bool) {
        let schema_pointer = append_pointer(pointer, "schema");
        match value.get("schema") {
            None => (self.any_at(doc_id, &schema_pointer), false),
            Some(schema) => (
                self.parse_schema(NodeView {
                    doc_id,
                    pointer: schema_pointer,
                    value: schema,
                }),
                true,
            ),
        }
    }

    /// The Encoding Objects a Media Type Object applies (§4.14.5): `encoding` by name on urlencoded and multipart content wherever `parse_encodings` admits it, and from OpenAPI 3.2 `prefixEncoding` and `itemEncoding` by position on request-body and response multipart content.
    /// `parse_media_object_schema` reports positional fields in an earlier document or in content read as one value, so here they are only left unread.
    fn parse_media_encodings(
        &mut self,
        media: &NodeView<'graph>,
        essence: &str,
        parse_encodings: bool,
        owner: ContentOwner,
    ) -> MediaEncodings {
        let multipart = essence.starts_with("multipart/");
        if self.version >= OasVersion::V3_2 && matches!(owner, ContentOwner::Payload) {
            if multipart {
                return self.parse_multipart_encodings(
                    media,
                    admits_form_data(essence),
                    owner,
                    &format!("'{essence}'"),
                    streams_multipart_parts(essence, media.value),
                );
            }
            let by_name = media.value.get("encoding").is_some();
            for field in POSITIONAL_ENCODING_FIELDS {
                if media.value.get(field).is_some() {
                    let pointer = append_pointer(&media.pointer, field);
                    self.sink.push(if by_name {
                        self.encoding_conflict(media.doc_id, &pointer, field)
                    } else {
                        self.warning_diagnostic(
                            CODE_ENCODING_IGNORED,
                            media.doc_id,
                            &pointer,
                            format!("'{field}' applies only to multipart media types and is ignored on '{essence}'"),
                        )
                    });
                }
            }
        }
        let by_name = match media.value.get("encoding") {
            Some(encoding) if multipart || essence == "application/x-www-form-urlencoded" => {
                let encoding = NodeView {
                    doc_id: media.doc_id,
                    pointer: append_pointer(&media.pointer, "encoding"),
                    value: encoding,
                };
                if parse_encodings {
                    self.parse_encoding_map(encoding, EncodingParent::FormFields, owner)
                } else {
                    self.sink.push(self.unsupported_diagnostic(
                        encoding.doc_id,
                        &encoding.pointer,
                        "response media type 'encoding' applies only from OpenAPI 3.2 and is ignored",
                    ));
                    Vec::new()
                }
            }
            _ => Vec::new(),
        };
        MediaEncodings {
            by_name,
            ..MediaEncodings::default()
        }
    }

    /// The error for a positional encoding field declared beside `encoding`, which the specification forbids in every Media Type Object and Encoding Object.
    fn encoding_conflict(&self, doc_id: DocId, pointer: &str, field: &str) -> Diagnostic {
        self.input_diagnostic(
            CODE_ENCODING_CONFLICT,
            doc_id,
            pointer,
            format!("'{field}' must not appear beside 'encoding' and is ignored"),
        )
    }

    /// The OpenAPI 3.2 `encoding`, `prefixEncoding` and `itemEncoding` of multipart content, a Media Type Object's or a nested part's.
    /// The positional fields beside `encoding` are an error and ignored, and `encoding` applies only to content that can be `multipart/form-data`, whose parts have names; `content` names the other content in that diagnostic.
    /// `streamed` says the content is a Media Type Object with `itemSchema`, whose every part is encoded by `itemEncoding`, so a `prefixEncoding` beside it is ignored.
    fn parse_multipart_encodings(
        &mut self,
        node: &NodeView<'graph>,
        form_data: bool,
        owner: ContentOwner,
        content: &str,
        streamed: bool,
    ) -> MediaEncodings {
        let mut encodings = MediaEncodings::default();
        let by_name = node.value.get("encoding");
        if by_name.is_some() {
            for field in POSITIONAL_ENCODING_FIELDS {
                if node.value.get(field).is_some() {
                    let diagnostic = self.encoding_conflict(
                        node.doc_id,
                        &append_pointer(&node.pointer, field),
                        field,
                    );
                    self.sink.push(diagnostic);
                }
            }
        } else {
            let parent = if form_data {
                EncodingParent::FormFields
            } else {
                EncodingParent::UnnamedParts
            };
            (encodings.by_position, encodings.item) =
                self.parse_positional_encodings(node, parent, owner, streamed);
        }
        if let Some(value) = by_name {
            let pointer = append_pointer(&node.pointer, "encoding");
            if form_data {
                encodings.by_name = self.parse_encoding_map(
                    NodeView {
                        doc_id: node.doc_id,
                        pointer,
                        value,
                    },
                    EncodingParent::FormFields,
                    owner,
                );
            } else {
                self.sink.push(self.warning_diagnostic(
                    CODE_ENCODING_IGNORED,
                    node.doc_id,
                    &pointer,
                    format!("'encoding' by name is not supported on {content}, since oasts matches parts by name only under multipart/form-data, and is ignored"),
                ));
            }
        }
        encodings
    }

    /// The `prefixEncoding` and `itemEncoding` of OpenAPI 3.2 multipart content. A `prefixEncoding` entry that is not an object is reported and takes the default encoding, so the entries after it keep their positions.
    fn parse_positional_encodings(
        &mut self,
        node: &NodeView<'graph>,
        parent: EncodingParent,
        owner: ContentOwner,
        streamed: bool,
    ) -> (Vec<EncodingObject>, Option<Box<EncodingObject>>) {
        let mut by_position = Vec::new();
        if let Some(value) = node.value.get("prefixEncoding") {
            let pointer = append_pointer(&node.pointer, "prefixEncoding");
            if streamed {
                // §4.14.5.2: `itemEncoding` with `itemSchema` is what streams multipart content, one Encoding Object for every part.
                self.sink.push(self.warning_diagnostic(
                    CODE_ENCODING_IGNORED,
                    node.doc_id,
                    &pointer,
                    "'prefixEncoding' does not apply beside 'itemSchema', whose every streamed part is encoded by 'itemEncoding', and is ignored".to_owned(),
                ));
            } else if let Some(entries) = value.as_array() {
                by_position.reserve_exact(entries.len());
                for (index, entry) in entries.iter().enumerate() {
                    let entry_node = NodeView {
                        doc_id: node.doc_id,
                        pointer: append_pointer_index(&pointer, index),
                        value: entry,
                    };
                    by_position.push(self.parse_encoding_entry(entry_node, parent, owner));
                }
            } else {
                self.shape_error(node.doc_id, &pointer, "prefixEncoding must be an array");
            }
        }
        let item = node.value.get("itemEncoding").and_then(|value| {
            let pointer = append_pointer(&node.pointer, "itemEncoding");
            if let Some(object) = value.as_object() {
                Some(Box::new(self.parse_encoding_object(
                    NodeView {
                        doc_id: node.doc_id,
                        pointer,
                        value,
                    },
                    object,
                    parent,
                    owner,
                )))
            } else {
                self.shape_error(node.doc_id, &pointer, "itemEncoding must be an object");
                None
            }
        });
        (by_position, item)
    }

    /// One `prefixEncoding` entry, or the default Encoding Object, reported, when the entry is not an object.
    fn parse_encoding_entry(
        &mut self,
        node: NodeView<'graph>,
        parent: EncodingParent,
        owner: ContentOwner,
    ) -> EncodingObject {
        if let Some(object) = node.value.as_object() {
            return self.parse_encoding_object(node, object, parent, owner);
        }
        self.shape_error(
            node.doc_id,
            &node.pointer,
            "prefixEncoding entry must be an object",
        );
        EncodingObject {
            content_type: None,
            headers: Vec::new(),
            style: None,
            explode: None,
            allow_reserved: false,
            allow_reserved_explicit: false,
            encodings: Vec::new(),
            prefix_encodings: Vec::new(),
            item_encoding: None,
            source: self.source(node.doc_id, &node.pointer),
        }
    }

    /// An `encoding` map, by name.
    fn parse_encoding_map(
        &mut self,
        node: NodeView<'graph>,
        parent: EncodingParent,
        owner: ContentOwner,
    ) -> Vec<(String, EncodingObject)> {
        let Some(object) = node.value.as_object() else {
            self.shape_error(node.doc_id, &node.pointer, "encoding must be an object");
            return Vec::new();
        };
        object
            .iter()
            .filter_map(|(name, value)| {
                let pointer = append_pointer(&node.pointer, name);
                let Some(object) = value.as_object() else {
                    self.shape_error(node.doc_id, &pointer, "encoding value must be an object");
                    return None;
                };
                let encoding = self.parse_encoding_object(
                    NodeView {
                        doc_id: node.doc_id,
                        pointer,
                        value,
                    },
                    object,
                    parent,
                    owner,
                );
                Some((name.clone(), encoding))
            })
            .collect()
    }

    /// One Encoding Object, `object` being its value, with the Encoding Objects nested in it.
    /// Under unnamed parts encoded by position, RFC 6570 fields are reported and ignored (§4.15.1.2).
    fn parse_encoding_object(
        &mut self,
        node: NodeView<'graph>,
        object: &'graph Map<String, Value>,
        parent: EncodingParent,
        owner: ContentOwner,
    ) -> EncodingObject {
        let content_type = object
            .get("contentType")
            .and_then(Value::as_str)
            .map(|value| {
                crate::media::split_media_type_list(value)
                    .unwrap_or_else(|()| vec![value])
                    .into_iter()
                    .map(str::trim)
                    .map(str::to_owned)
                    .collect()
            });
        let headers = object.get("headers").map_or_else(Vec::new, |headers| {
            self.parse_encoding_headers(NodeView {
                doc_id: node.doc_id,
                pointer: append_pointer(&node.pointer, "headers"),
                value: headers,
            })
        });
        let mut encoding = EncodingObject {
            content_type,
            headers,
            style: None,
            explode: None,
            allow_reserved: false,
            allow_reserved_explicit: false,
            encodings: Vec::new(),
            prefix_encodings: Vec::new(),
            item_encoding: None,
            source: self.source(node.doc_id, &node.pointer),
        };
        match parent {
            EncodingParent::FormFields => {
                encoding.style = self.parse_param_style(&node, object, "encoding");
                encoding.explode = object.get("explode").and_then(Value::as_bool);
                encoding.allow_reserved = bool_field(object, "allowReserved");
                encoding.allow_reserved_explicit =
                    object.get("allowReserved").is_some_and(Value::is_boolean);
            }
            EncodingParent::UnnamedParts => {
                for field in ["style", "explode", "allowReserved"] {
                    if object.contains_key(field) {
                        self.sink.push(self.warning_diagnostic(
                            CODE_ENCODING_IGNORED,
                            node.doc_id,
                            &append_pointer(&node.pointer, field),
                            format!("'{field}' does not apply to a part encoded by position outside multipart/form-data and is ignored"),
                        ));
                    }
                }
            }
        }
        let nested = self.parse_nested_encodings(&node, &encoding, owner);
        encoding.encodings = nested.by_name;
        encoding.prefix_encodings = nested.by_position;
        encoding.item_encoding = nested.item;
        encoding
    }

    /// The Encoding Objects an Encoding Object nests (§4.15.2), which apply only in OpenAPI 3.2 request-body and response content, to a part whose `contentType` can be multipart and is not ignored for RFC 6570 fields.
    fn parse_nested_encodings(
        &mut self,
        node: &NodeView<'graph>,
        encoding: &EncodingObject,
        owner: ContentOwner,
    ) -> MediaEncodings {
        if NESTED_ENCODING_FIELDS
            .iter()
            .all(|field| node.value.get(field).is_none())
        {
            return MediaEncodings::default();
        }
        let essences = content_type_essences(encoding.content_type.as_deref()).collect::<Vec<_>>();
        let multipart = essences.iter().any(|essence| admits_multipart(essence));
        let urlencoded = essences
            .iter()
            .any(|essence| essence == "application/x-www-form-urlencoded");
        let ignored = if self.version < OasVersion::V3_2 {
            NestedEncodingsIgnored::BeforeV3_2
        } else if matches!(owner, ContentOwner::WholeValue) {
            NestedEncodingsIgnored::WholeValue
        } else if encoding.has_rfc6570_fields() {
            // Only a form-field parent leaves these fields set: under unnamed parts they are not read.
            NestedEncodingsIgnored::ContentTypeIgnored
        } else if !multipart {
            NestedEncodingsIgnored::NotMultipart
        } else {
            return self.parse_multipart_encodings(
                node,
                essences.iter().any(|essence| admits_form_data(essence)),
                owner,
                "a multipart part other than multipart/form-data",
                false,
            );
        };
        let diagnostics = NESTED_ENCODING_FIELDS
            .iter()
            .filter(|field| node.value.get(**field).is_some())
            .map(|field| {
                let (code, message) = match ignored {
                    NestedEncodingsIgnored::BeforeV3_2 => (
                        CODE_UNSUPPORTED,
                        format!("Encoding Object '{field}' requires OpenAPI 3.2 and is ignored"),
                    ),
                    NestedEncodingsIgnored::WholeValue => (
                        CODE_ENCODING_IGNORED,
                        format!(
                            "nested '{field}' does not apply to parameter, header or querystring content and is ignored"
                        ),
                    ),
                    // The specification forbids the positional fields beside `encoding` wherever they are declared.
                    NestedEncodingsIgnored::ContentTypeIgnored | NestedEncodingsIgnored::NotMultipart
                        if *field != "encoding" && node.value.get("encoding").is_some() =>
                    {
                        return self.encoding_conflict(
                            node.doc_id,
                            &append_pointer(&node.pointer, field),
                            field,
                        );
                    }
                    NestedEncodingsIgnored::ContentTypeIgnored => (
                        CODE_ENCODING_IGNORED,
                        format!(
                            "nested '{field}' is ignored because 'style', 'explode' or 'allowReserved' makes this part's contentType ignored"
                        ),
                    ),
                    NestedEncodingsIgnored::NotMultipart if *field == "encoding" && urlencoded => (
                        CODE_ENCODING_IGNORED,
                        "nested 'encoding' on an application/x-www-form-urlencoded part is not supported and is ignored".to_owned(),
                    ),
                    NestedEncodingsIgnored::NotMultipart => (
                        CODE_ENCODING_IGNORED,
                        format!(
                            "nested '{field}' applies only to a part whose contentType is a multipart media type and is ignored"
                        ),
                    ),
                };
                self.warning_diagnostic(
                    code,
                    node.doc_id,
                    &append_pointer(&node.pointer, field),
                    message,
                )
            })
            .collect::<Vec<_>>();
        self.sink.extend(diagnostics);
        MediaEncodings::default()
    }

    fn parse_encoding_headers(&mut self, node: NodeView<'graph>) -> Vec<(String, EncodingHeader)> {
        let Some(object) = node.value.as_object() else {
            self.shape_error(
                node.doc_id,
                &node.pointer,
                "encoding headers must be an object",
            );
            return Vec::new();
        };
        object
            .iter()
            .filter_map(|(name, value)| {
                let pointer = append_pointer(&node.pointer, name);
                let header_node = self.resolve_object(
                    NodeView {
                        doc_id: node.doc_id,
                        pointer,
                        value,
                    },
                    "encoding header",
                )?;
                let header = header_node.value.as_object()?;
                let (schema, content_media_type) =
                    match self.parse_content_schema(&header_node, header, "encoding header") {
                        ContentSchema::NotDeclared => {
                            let schema_pointer = append_pointer(&header_node.pointer, "schema");
                            let schema = match header.get("schema") {
                                Some(schema) => self.parse_schema(NodeView {
                                    doc_id: header_node.doc_id,
                                    pointer: schema_pointer,
                                    value: schema,
                                }),
                                None => self.unsupported_schema(
                                    header_node.doc_id,
                                    &schema_pointer,
                                    "encoding header content or missing schema is not supported",
                                ),
                            };
                            (schema, None)
                        }
                        ContentSchema::Empty => {
                            let schema_pointer = append_pointer(&header_node.pointer, "schema");
                            (
                                self.unsupported_schema(
                                    header_node.doc_id,
                                    &schema_pointer,
                                    "encoding header content or missing schema is not supported",
                                ),
                                None,
                            )
                        }
                        ContentSchema::Parsed { media_type, schema } => (*schema, Some(media_type)),
                        ContentSchema::Invalid => return None,
                    };
                Some((
                    name.clone(),
                    EncodingHeader {
                        required: bool_field(header, "required"),
                        schema,
                        content_media_type,
                        source: self.source(header_node.doc_id, &header_node.pointer),
                    },
                ))
            })
            .collect()
    }

    fn parse_param_style(
        &mut self,
        node: &NodeView<'graph>,
        object: &Map<String, Value>,
        kind: &str,
    ) -> Option<ParamStyle> {
        let value = object.get("style")?;
        let style = match value.as_str() {
            Some("form") => ParamStyle::Form,
            Some("simple") => ParamStyle::Simple,
            Some("label") => ParamStyle::Label,
            Some("matrix") => ParamStyle::Matrix,
            Some("spaceDelimited") => ParamStyle::SpaceDelimited,
            Some("pipeDelimited") => ParamStyle::PipeDelimited,
            Some("deepObject") => ParamStyle::DeepObject,
            // OAS 3.2 §4.12.3 adds `cookie` for Parameter Objects only; an Encoding Object takes the query styles.
            Some("cookie") if kind == "parameter" && self.version >= OasVersion::V3_2 => {
                ParamStyle::Cookie
            }
            _ => {
                self.shape_error(
                    node.doc_id,
                    &append_pointer(&node.pointer, "style"),
                    format!(
                        "{kind}.style must be form, simple, label, matrix, spaceDelimited, pipeDelimited, or deepObject"
                    ),
                );
                return None;
            }
        };
        Some(style)
    }

    fn parse_servers(&mut self, node: NodeView<'graph>) -> Vec<ServerEntry> {
        let Some(values) = node.value.as_array() else {
            self.shape_error(node.doc_id, &node.pointer, "servers must be an array");
            return Vec::new();
        };
        values
            .iter()
            .enumerate()
            .filter_map(|(index, value)| {
                let pointer = append_pointer_index(&node.pointer, index);
                let Some(server) = value.as_object() else {
                    self.shape_error(node.doc_id, &pointer, "server must be an object");
                    return None;
                };
                let Some(url) = server.get("url").and_then(Value::as_str) else {
                    self.shape_error(
                        node.doc_id,
                        &append_pointer(&pointer, "url"),
                        "server.url must be a string",
                    );
                    return None;
                };
                if self.version >= OasVersion::V3_2 {
                    self.diagnose_repeated_server_variables(node.doc_id, &pointer, url);
                }
                self.diagnose_older_server_name(node.doc_id, &pointer, server);
                let variables = server.get("variables").map_or_else(Vec::new, |variables| {
                    self.parse_server_variables(NodeView {
                        doc_id: node.doc_id,
                        pointer: append_pointer(&pointer, "variables"),
                        value: variables,
                    })
                });
                Some(ServerEntry {
                    url: url.to_owned(),
                    variables,
                    source: self.source(node.doc_id, &pointer),
                })
            })
            .collect()
    }

    /// The Server Object `name` OpenAPI 3.2 added. An earlier document does not define the field, so it is reported and ignored.
    fn diagnose_older_server_name(
        &mut self,
        doc_id: DocId,
        server_pointer: &str,
        server: &Map<String, Value>,
    ) {
        if self.version < OasVersion::V3_2 && server.contains_key("name") {
            self.sink.push(self.unsupported_diagnostic(
                doc_id,
                &append_pointer(server_pointer, "name"),
                "server 'name' requires OpenAPI 3.2 and is ignored",
            ));
        }
    }

    /// Reports each variable a server URL template names more than once. The template grammar (`server-variable = "{" server-variable-name "}"`, where a name is anything but a brace) makes every brace pair one variable expression.
    fn diagnose_repeated_server_variables(
        &mut self,
        doc_id: DocId,
        server_pointer: &str,
        url: &str,
    ) {
        let mut seen: HashSet<&str> = HashSet::new();
        let mut reported: HashSet<&str> = HashSet::new();
        let mut rest = url;
        while let Some(open) = rest.find('{') {
            let after_open = &rest[open + 1..];
            let Some(close) = after_open.find('}') else {
                break;
            };
            let name = &after_open[..close];
            if name.is_empty() {
                // `{}` names no variable; the template grammar rejects it on its own.
            } else if !seen.insert(name) && reported.insert(name) {
                self.sink.push(self.input_diagnostic(
                    CODE_SERVER_VAR_REPEATED,
                    doc_id,
                    &append_pointer(server_pointer, "url"),
                    format!(
                        "server URL '{url}' names variable '{name}' more than once; OpenAPI 3.2 allows each variable once per URL template"
                    ),
                ));
            }
            rest = &after_open[close + 1..];
        }
    }

    fn parse_server_variables(&mut self, node: NodeView<'graph>) -> Vec<(String, ServerVariable)> {
        let Some(object) = node.value.as_object() else {
            self.shape_error(
                node.doc_id,
                &node.pointer,
                "server variables must be an object",
            );
            return Vec::new();
        };
        object
            .iter()
            .filter_map(|(name, value)| {
                let pointer = append_pointer(&node.pointer, name);
                let Some(variable) = value.as_object() else {
                    self.shape_error(node.doc_id, &pointer, "server variable must be an object");
                    return None;
                };
                let Some(default) = variable.get("default").and_then(Value::as_str) else {
                    self.shape_error(
                        node.doc_id,
                        &append_pointer(&pointer, "default"),
                        "server variable default must be a string",
                    );
                    return None;
                };
                let raw_enum_empty = matches!(
                    variable.get("enum"),
                    Some(Value::Array(values)) if values.is_empty()
                );
                let enum_values = match variable.get("enum") {
                    None => Vec::new(),
                    Some(Value::Array(values)) => values
                        .iter()
                        .enumerate()
                        .filter_map(|(index, value)| {
                            value.as_str().map(str::to_owned).or_else(|| {
                                self.shape_error(
                                    node.doc_id,
                                    &append_pointer_index(&append_pointer(&pointer, "enum"), index),
                                    "server variable enum values must be strings",
                                );
                                None
                            })
                        })
                        .collect(),
                    Some(_) => {
                        self.shape_error(
                            node.doc_id,
                            &append_pointer(&pointer, "enum"),
                            "server variable enum must be an array",
                        );
                        Vec::new()
                    }
                };
                if raw_enum_empty {
                    let enum_pointer = append_pointer(&pointer, "enum");
                    let message = format!("server variable '{name}' declares an empty enum");
                    if self.version >= OasVersion::V3_1 {
                        self.sink.push(self.input_diagnostic(
                            CODE_SERVER_VAR_ENUM_EMPTY,
                            node.doc_id,
                            &enum_pointer,
                            message,
                        ));
                    } else {
                        self.sink.push(self.warning_diagnostic(
                            CODE_SERVER_VAR_ENUM_EMPTY,
                            node.doc_id,
                            &enum_pointer,
                            message,
                        ));
                    }
                }
                if !enum_values.is_empty() && !enum_values.iter().any(|value| value == default) {
                    let default_pointer = append_pointer(&pointer, "default");
                    let message = format!(
                        "server variable '{name}' default '{default}' is not one of its enum values"
                    );
                    if self.version >= OasVersion::V3_1 {
                        self.sink.push(self.input_diagnostic(
                            CODE_SERVER_VAR_DEFAULT,
                            node.doc_id,
                            &default_pointer,
                            message,
                        ));
                    } else {
                        self.sink.push(self.warning_diagnostic(
                            CODE_SERVER_VAR_DEFAULT,
                            node.doc_id,
                            &default_pointer,
                            message,
                        ));
                    }
                }
                Some((
                    name.clone(),
                    ServerVariable {
                        default: default.to_owned(),
                        enum_values,
                    },
                ))
            })
            .collect()
    }

    fn parse_security_requirements(&mut self, node: NodeView<'graph>) -> Vec<SecurityRequirement> {
        let Some(values) = node.value.as_array() else {
            self.shape_error(node.doc_id, &node.pointer, "security must be an array");
            return Vec::new();
        };
        values
            .iter()
            .enumerate()
            .filter_map(|(index, value)| {
                let pointer = append_pointer_index(&node.pointer, index);
                let Some(requirement) = value.as_object() else {
                    self.shape_error(
                        node.doc_id,
                        &pointer,
                        "security requirement must be an object",
                    );
                    return None;
                };
                let mut parsed = Vec::new();
                let mut valid = true;
                for (name, value) in requirement {
                    let scopes_pointer = append_pointer(&pointer, name);
                    let Some(scopes) = value.as_array() else {
                        self.shape_error(
                            node.doc_id,
                            &scopes_pointer,
                            "security requirement scopes must be an array",
                        );
                        valid = false;
                        continue;
                    };
                    let mut parsed_scopes = Vec::new();
                    for (index, value) in scopes.iter().enumerate() {
                        match value.as_str() {
                            Some(scope) => parsed_scopes.push(scope.to_owned()),
                            None => {
                                self.shape_error(
                                    node.doc_id,
                                    &append_pointer_index(&scopes_pointer, index),
                                    "security requirement scopes must be strings",
                                );
                                valid = false;
                            }
                        }
                    }
                    parsed.push((name.clone(), parsed_scopes));
                }
                valid.then_some(parsed)
            })
            .collect()
    }

    fn parse_security_schemes(&mut self, root: &NodeView<'graph>) -> Vec<NamedSecurityScheme> {
        let Some(value) = root
            .value
            .get("components")
            .and_then(|components| components.get("securitySchemes"))
        else {
            return Vec::new();
        };
        let pointer = "/components/securitySchemes";
        let Some(object) = value.as_object() else {
            self.shape_error(
                root.doc_id,
                pointer,
                "components.securitySchemes must be an object",
            );
            return Vec::new();
        };
        object
            .iter()
            .filter_map(|(name, value)| {
                let scheme_pointer = append_pointer(pointer, name);
                if self.version >= OasVersion::V3_2 && looks_like_uri_reference(name) {
                    self.sink.push(self.warning_diagnostic(
                        CODE_SECURITY_SCHEME_URI_NAME,
                        root.doc_id,
                        &scheme_pointer,
                        format!(
                            "security scheme component name '{name}' looks like a URI reference; a security requirement key spelled the same is read as this component name rather than resolved as a URI, which OpenAPI 3.2 does not recommend"
                        ),
                    ));
                }
                let scheme_node = self.resolve_object(
                    NodeView {
                        doc_id: root.doc_id,
                        pointer: scheme_pointer,
                        value,
                    },
                    "security scheme",
                )?;
                self.parse_security_scheme(name, &scheme_node)
            })
            .collect()
    }

    /// Lowers one Security Scheme Object, already resolved past any Reference Object, under the name the document's security requirements use for it.
    fn parse_security_scheme(
        &mut self,
        name: &str,
        scheme_node: &NodeView<'graph>,
    ) -> Option<NamedSecurityScheme> {
        let scheme = scheme_node.value.as_object()?;
        Some(self.parse_security_scheme_object(name, scheme_node, scheme))
    }

    /// [`Self::parse_security_scheme`] for a node already known to be an object, whose members are `scheme`.
    fn parse_security_scheme_object(
        &mut self,
        name: &str,
        scheme_node: &NodeView<'graph>,
        scheme: &Map<String, Value>,
    ) -> NamedSecurityScheme {
        let kind = match scheme.get("type").and_then(Value::as_str) {
            Some("http") => SecKind::Http {
                scheme: string_field(scheme, "scheme").unwrap_or_default(),
                bearer_format: string_field(scheme, "bearerFormat"),
            },
            Some("apiKey") => match scheme.get("in").and_then(Value::as_str) {
                Some("query") => SecKind::ApiKey {
                    location: ParamLocation::Query,
                    name: string_field(scheme, "name").unwrap_or_default(),
                },
                Some("header") => SecKind::ApiKey {
                    location: ParamLocation::Header,
                    name: string_field(scheme, "name").unwrap_or_default(),
                },
                Some("cookie") => SecKind::ApiKey {
                    location: ParamLocation::Cookie,
                    name: string_field(scheme, "name").unwrap_or_default(),
                },
                _ => SecKind::Other,
            },
            Some("oauth2") => SecKind::OAuth2 {
                flows: self.parse_oauth_flows(scheme_node, scheme),
                metadata_url: self.parse_oauth2_metadata_url(scheme_node, scheme),
            },
            Some("openIdConnect") => SecKind::OpenIdConnect {
                url: string_field(scheme, "openIdConnectUrl").unwrap_or_default(),
            },
            Some("mutualTLS") => SecKind::MutualTls,
            _ => SecKind::Other,
        };
        if !matches!(kind, SecKind::OAuth2 { .. })
            && scheme.contains_key("oauth2MetadataUrl")
            && self.reads_oas32_security_scheme_field(scheme_node, "oauth2MetadataUrl")
        {
            self.sink.push(self.warning_diagnostic(
                CODE_SECURITY_SCHEME_FIELD,
                scheme_node.doc_id,
                &append_pointer(&scheme_node.pointer, "oauth2MetadataUrl"),
                "security scheme 'oauth2MetadataUrl' applies only to oauth2 schemes and is ignored",
            ));
        }
        let deprecated = match scheme.get("deprecated") {
            Some(value) if self.reads_oas32_security_scheme_field(scheme_node, "deprecated") => {
                value.as_bool().unwrap_or_else(|| {
                    self.sink.push(self.warning_diagnostic(
                        CODE_SECURITY_SCHEME_FIELD,
                        scheme_node.doc_id,
                        &append_pointer(&scheme_node.pointer, "deprecated"),
                        "security scheme 'deprecated' must be a boolean and is ignored",
                    ));
                    false
                })
            }
            _ => false,
        };
        NamedSecurityScheme {
            name: name.to_owned(),
            kind,
            deprecated,
            source: self.source(scheme_node.doc_id, &scheme_node.pointer),
        }
    }

    /// Whether a Security Scheme Object field OpenAPI 3.2 introduced is read: in an earlier document it is diagnosed and ignored instead.
    fn reads_oas32_security_scheme_field(
        &mut self,
        scheme_node: &NodeView<'graph>,
        field: &str,
    ) -> bool {
        if self.version >= OasVersion::V3_2 {
            return true;
        }
        self.sink.push(self.unsupported_diagnostic(
            scheme_node.doc_id,
            &append_pointer(&scheme_node.pointer, field),
            format!("security scheme '{field}' requires OpenAPI 3.2 and is ignored"),
        ));
        false
    }

    /// Reads an oauth2 scheme's OpenAPI 3.2 `oauth2MetadataUrl`, which RFC 8414 serves over TLS, so only an absolute `https` URL is kept.
    fn parse_oauth2_metadata_url(
        &mut self,
        scheme_node: &NodeView<'graph>,
        scheme: &Map<String, Value>,
    ) -> Option<String> {
        let value = scheme.get("oauth2MetadataUrl")?;
        if !self.reads_oas32_security_scheme_field(scheme_node, "oauth2MetadataUrl") {
            return None;
        }
        let url = value
            .as_str()
            // The URL parser drops tabs and newlines and tolerates spaces, so the string itself is checked for them first.
            .filter(|url| {
                !url.contains(|character: char| character.is_whitespace() || character.is_control())
                    && url::Url::parse(url).is_ok_and(|parsed| parsed.scheme() == "https")
            });
        if url.is_none() {
            self.sink.push(self.warning_diagnostic(
                CODE_SECURITY_SCHEME_FIELD,
                scheme_node.doc_id,
                &append_pointer(&scheme_node.pointer, "oauth2MetadataUrl"),
                "security scheme 'oauth2MetadataUrl' must be an absolute https URL, since the authorization server metadata it names requires TLS, and is ignored",
            ));
        }
        url.map(str::to_owned)
    }

    /// Reads the OpenAPI 3.2 security requirement keys that name no entry-document component as URI references to Security Scheme Objects, and renames each to the scheme it reaches.
    ///
    /// A key equal to a component name of the entry document is that component (OAS 3.2 §4.30), so it is never resolved.
    /// A key that reads as a URI reference (see [`looks_like_uri_reference`]) is resolved against the base of the document its requirement is written in; a bare name is not, so a misspelled component name is never retrieved as a relative document.
    /// A key reaching an entry component takes that component's name; any other scheme is appended to `schemes` once, under the component name it has in its own document (or the last pointer token, or the document's file stem), suffixed `_1`, `_2`, … when that name is already an entry component's, another reached scheme's, or a key left unresolved.
    /// A key that reaches no Security Scheme Object stays as written, so the client model reports it as an undeclared scheme.
    /// It runs once over the finished requirements rather than inside operation parsing, which may run in parallel, so names are assigned in one source order.
    fn resolve_security_requirement_uris(
        &mut self,
        root: &NodeView<'graph>,
        sites: &mut [SecuritySite<'_>],
        schemes: &mut Vec<NamedSecurityScheme>,
    ) {
        let component_names: HashSet<&str> = root
            .value
            .get("components")
            .and_then(|components| components.get("securitySchemes"))
            .and_then(Value::as_object)
            .map(|object| object.keys().map(String::as_str).collect())
            .unwrap_or_default();
        // Each key's target and the scheme it reaches past any Reference Object, resolved once per document and key, and once per target.
        let mut resolved: HashMap<(DocId, String), Option<ReachedScheme<'graph>>> = HashMap::new();
        let mut chained: HashMap<(DocId, String), Option<NodeView<'graph>>> = HashMap::new();
        let mut unresolved: HashSet<String> = HashSet::new();
        for (doc_id, pointer, requirements) in sites.iter() {
            for (key, _) in requirements.iter().flatten() {
                if component_names.contains(key.as_str()) {
                    continue;
                }
                let reached = resolved.entry((*doc_id, key.clone())).or_insert_with(|| {
                    self.reach_security_scheme(*doc_id, pointer, key, &mut chained)
                });
                if reached.is_none() {
                    unresolved.insert(key.clone());
                }
            }
        }
        let mut names = AssignedSchemeNames::default();
        for scheme in schemes.iter() {
            names.assign(scheme.source.clone(), &scheme.name);
        }
        let taken = ReservedSchemeNames {
            entry: root.doc_id,
            component_names: &component_names,
            unresolved: &unresolved,
        };
        for (doc_id, _, requirements) in sites.iter_mut() {
            for requirement in requirements.iter_mut() {
                let mut renamed = false;
                for (key, _) in requirement.iter_mut() {
                    if component_names.contains(key.as_str()) {
                        continue;
                    }
                    let Some(reached) = resolved.get(&(*doc_id, key.clone())).cloned().flatten()
                    else {
                        continue;
                    };
                    *key = self.name_reached_scheme(&reached, &taken, &mut names, schemes);
                    renamed = true;
                }
                if renamed {
                    merge_repeated_scheme_names(requirement);
                }
            }
        }
    }

    /// The Security Scheme Object a URI-shaped requirement key written at `pointer` reaches, or `None` when the key is a bare name, resolves to nothing, or reaches something that declares no security scheme `type`.
    fn reach_security_scheme(
        &mut self,
        doc_id: DocId,
        pointer: &str,
        key: &str,
        chained: &mut HashMap<(DocId, String), Option<NodeView<'graph>>>,
    ) -> Option<ReachedScheme<'graph>> {
        if !looks_like_uri_reference(key) {
            return None;
        }
        let node = self.graph.resolve_from(doc_id, pointer, key).ok()?;
        let openapi_root = self
            .graph
            .document(node.doc_id)
            .is_some_and(|document| document.oas_version.is_some());
        if !may_name_security_scheme(&node.json_pointer, node.value, openapi_root) {
            return None;
        }
        let target = NodeView {
            doc_id: node.doc_id,
            pointer: node.json_pointer,
            value: node.value,
        };
        let (scheme, object) = chained
            .entry((target.doc_id, target.pointer.clone()))
            .or_insert_with(|| self.resolve_object(target.clone(), "security scheme"))
            .clone()
            .and_then(|scheme| {
                let object = scheme.value.as_object().filter(|object| {
                    object
                        .get("type")
                        .and_then(Value::as_str)
                        .is_some_and(|kind| SECURITY_SCHEME_TYPES.contains(&kind))
                })?;
                Some((scheme, object))
            })?;
        Some(ReachedScheme {
            target,
            scheme,
            object,
        })
    }

    /// The name a security requirement key reaching `reached` takes, parsing the scheme the first time it is reached.
    fn name_reached_scheme(
        &mut self,
        reached: &ReachedScheme<'graph>,
        taken: &ReservedSchemeNames<'_>,
        names: &mut AssignedSchemeNames,
        schemes: &mut Vec<NamedSecurityScheme>,
    ) -> String {
        let ReachedScheme {
            target,
            scheme,
            object,
        } = reached;
        let base = self.reached_scheme_base_name(target);
        // A key naming an entry component by its own pointer is that component, even when an earlier component is a Reference Object to the same scheme.
        if target.doc_id == taken.entry
            && target.pointer == append_pointer("/components/securitySchemes", &base)
            && taken.component_names.contains(base.as_str())
        {
            return base;
        }
        let identity = self.source(scheme.doc_id, &scheme.pointer);
        if let Some(name) = names.by_source.get(&identity) {
            return name.clone();
        }
        let is_taken = |candidate: &str| {
            taken.component_names.contains(candidate)
                || taken.unresolved.contains(candidate)
                || names.taken.contains(candidate)
        };
        let mut name = base.clone();
        let mut suffix = 1_u64;
        while is_taken(&name) {
            name = format!("{base}_{suffix}");
            suffix += 1;
        }
        let parsed = self.parse_security_scheme_object(&name, scheme, object);
        schemes.push(parsed);
        names.assign(identity, &name);
        name
    }

    /// The name the target of a security requirement URI has where it is declared: its component name under `components/securitySchemes`, otherwise the last token of its pointer, or the file stem of a document that is the scheme itself.
    fn reached_scheme_base_name(&self, target: &NodeView<'graph>) -> String {
        let token = match target.pointer.rsplit_once('/') {
            None => self
                .graph
                .document(target.doc_id)
                .and_then(|document| document.location.file_stem())
                .unwrap_or_default()
                .to_owned(),
            Some((_, last)) => last.replace("~1", "/").replace("~0", "~"),
        };
        if token.is_empty() {
            "securityScheme".to_owned()
        } else {
            token
        }
    }

    fn parse_oauth_flows(
        &mut self,
        scheme_node: &NodeView<'graph>,
        scheme: &Map<String, Value>,
    ) -> OAuthFlows {
        let empty = |declared| OAuthFlows {
            declared,
            implicit: None,
            password: None,
            client_credentials: None,
            authorization_code: None,
            device_authorization: None,
        };
        let Some(value) = scheme.get("flows") else {
            return empty(false);
        };
        let flows_pointer = append_pointer(&scheme_node.pointer, "flows");
        let Some(flows) = value.as_object() else {
            self.shape_error(
                scheme_node.doc_id,
                &flows_pointer,
                "OAuth2 flows must be an object",
            );
            return empty(true);
        };
        for key in flows.keys() {
            if key.starts_with("x-") {
                continue;
            }
            let known = matches!(
                key.as_str(),
                "implicit" | "password" | "clientCredentials" | "authorizationCode"
            ) || (self.version >= OasVersion::V3_2 && key == "deviceAuthorization");
            if !known {
                self.sink.push(self.input_diagnostic(
                    CODE_SECURITY_FLOWS_SHAPE,
                    scheme_node.doc_id,
                    &append_pointer(&flows_pointer, key),
                    format!("unrecognized OAuth2 flow '{key}'"),
                ));
            }
        }
        OAuthFlows {
            declared: true,
            implicit: self.parse_oauth_flow(scheme_node.doc_id, &flows_pointer, flows, "implicit"),
            password: self.parse_oauth_flow(scheme_node.doc_id, &flows_pointer, flows, "password"),
            client_credentials: self.parse_oauth_flow(
                scheme_node.doc_id,
                &flows_pointer,
                flows,
                "clientCredentials",
            ),
            authorization_code: self.parse_oauth_flow(
                scheme_node.doc_id,
                &flows_pointer,
                flows,
                "authorizationCode",
            ),
            device_authorization: if self.version >= OasVersion::V3_2 {
                self.parse_oauth_flow(
                    scheme_node.doc_id,
                    &flows_pointer,
                    flows,
                    "deviceAuthorization",
                )
            } else {
                None
            },
        }
    }

    fn parse_oauth_flow(
        &mut self,
        doc_id: DocId,
        flows_pointer: &str,
        flows: &Map<String, Value>,
        key: &str,
    ) -> Option<OAuthFlow> {
        let value = flows.get(key)?;
        let pointer = append_pointer(flows_pointer, key);
        let Some(flow) = value.as_object() else {
            self.shape_error(doc_id, &pointer, "OAuth2 flow must be an object");
            return None;
        };
        let scopes = match flow.get("scopes") {
            None => {
                self.sink.push(self.input_diagnostic(
                    CODE_SECURITY_FLOWS_SHAPE,
                    doc_id,
                    &pointer,
                    "OAuth2 flow requires a scopes map",
                ));
                Vec::new()
            }
            Some(value) => {
                let scopes_pointer = append_pointer(&pointer, "scopes");
                match value.as_object() {
                    Some(scopes) if scopes.values().all(Value::is_string) => scopes
                        .iter()
                        .map(|(name, description)| {
                            (
                                name.clone(),
                                description.as_str().unwrap_or_default().to_owned(),
                            )
                        })
                        .collect(),
                    _ => {
                        self.sink.push(self.input_diagnostic(
                            CODE_SECURITY_FLOWS_SHAPE,
                            doc_id,
                            &scopes_pointer,
                            "OAuth2 scopes must map scope names to description strings",
                        ));
                        Vec::new()
                    }
                }
            }
        };
        Some(OAuthFlow {
            authorization_url: string_field(flow, "authorizationUrl"),
            device_authorization_url: if key == "deviceAuthorization" {
                string_field(flow, "deviceAuthorizationUrl")
            } else {
                None
            },
            token_url: string_field(flow, "tokenUrl"),
            refresh_url: string_field(flow, "refreshUrl"),
            scopes,
        })
    }

    /// Lowers one schema, then applies the one rewrite that has to see the finished node: a `not`
    /// whose subschema admits every instance says that no instance is valid, exactly as the boolean
    /// schema `false` does, and lowers the same way.
    ///
    /// It runs *after* the whole dispatch rather than as an early return inside it. Returning early
    /// skipped every sibling keyword the dispatch would have parsed — not only their unsupported-
    /// keyword warnings but their shape validation — so `{ not: {}, oneOf: "invalid" }` generated
    /// successfully and exit 0 where the same document without the `not` is a fatal `OASTS2102`.
    /// A keyword that says "no instance is valid" says nothing about whether the document is valid.
    fn parse_schema(&mut self, node: NodeView<'graph>) -> SchemaNode {
        if self.version >= OasVersion::V3_1
            && let Some(dialect) = node.value.get("$schema")
        {
            self.diagnose_dialect(
                node.doc_id,
                &append_pointer(&node.pointer, "$schema"),
                dialect,
            );
        }
        let outer = std::mem::replace(&mut self.admits_no_instance, false);
        let lowered = self.parse_schema_dispatch(node);
        let admits_no_instance = std::mem::replace(&mut self.admits_no_instance, outer);
        if !admits_no_instance && !node_negates_everything(&lowered) {
            return lowered;
        }
        // `Unknown` is the parser's record that it could not represent something, and the validators
        // artifact refuses rather than emitting a check for it. Rewriting that to `Never` would turn
        // a refusal into a generated validator, which is a wider change than this rule.
        if matches!(lowered, SchemaNode::Unknown { .. }) {
            return lowered;
        }
        let mut meta = lowered.into_meta();
        let mut applicators = meta
            .validation_applicators
            .take()
            .map(|applicators| *applicators)
            .unwrap_or_default();
        // The node already admits nothing, so restating the negation would only reject a second
        // time what the node rejects on its own.
        applicators.not = None;
        meta.validation_applicators = box_if_populated(applicators);
        // Nullability widens, and there is nothing left to widen: `never | null` would admit the one
        // value the schema is most explicit about rejecting. The empty-enum lowering clears it for
        // the same reason.
        meta.nullable = false;
        SchemaNode::Never { meta }
    }

    fn parse_schema_dispatch(&mut self, node: NodeView<'graph>) -> SchemaNode {
        if let Some(boolean) = node.value.as_bool() {
            let meta = self.schema_meta(&node, None);
            if self.version >= OasVersion::V3_1 {
                return if boolean {
                    SchemaNode::Any { meta }
                } else {
                    SchemaNode::Never { meta }
                };
            }
            return self.unsupported_schema(
                node.doc_id,
                &node.pointer,
                "boolean schemas require OpenAPI 3.1",
            );
        }
        let Some(object) = node.value.as_object() else {
            return self.unsupported_schema(
                node.doc_id,
                &node.pointer,
                "schema must be an object or a boolean schema (OpenAPI 3.1 or later)",
            );
        };
        // Checked before any dispatch below, since the `$ref`, `allOf`, dynamic-reference, tuple and
        // typed paths all return without reading the discriminator.
        if object.get("discriminator").is_some_and(Value::is_object)
            && !object.contains_key("oneOf")
            && !object.contains_key("anyOf")
        {
            self.sink.push(self.warning_diagnostic(
                CODE_DISCRIMINATOR_IGNORED,
                node.doc_id,
                &append_pointer(&node.pointer, "discriminator"),
                "'discriminator' without 'oneOf' or 'anyOf' is valid but generates no union; schemas extending this one through 'allOf' stay intersections and the discriminator is ignored",
            ));
        }
        if self.version < OasVersion::V3_2
            && object
                .get("xml")
                .and_then(Value::as_object)
                .is_some_and(|xml| xml.contains_key("nodeType"))
        {
            self.sink.push(self.unsupported_diagnostic(
                node.doc_id,
                &append_pointer(&append_pointer(&node.pointer, "xml"), "nodeType"),
                "XML Object 'nodeType' requires OpenAPI 3.2 and is ignored",
            ));
        }
        let mut meta = self.schema_meta(&node, Some(object));
        if self.version >= OasVersion::V3_1
            && meta.validation_applicators().property_names.is_some()
        {
            self.sink.push(self.warning_diagnostic(
                CODE_UNAPPLIED_NARROWING,
                node.doc_id,
                &append_pointer(&node.pointer, "propertyNames"),
                "schema keyword 'propertyNames' narrows validation but its constraint is not applied to the emitted type; the validators artifact enforces it instead",
            ));
        }
        // One three-way classification of the `not` subschema: it admits everything (the caller
        // lowers the whole node to `Never`, silently), it admits nothing (a no-op that narrows
        // nothing and is equally silent), or it narrows in a way TypeScript cannot express, which is
        // the only case that warns. The lowering itself waits for the caller, because it is a
        // `return` and would carry every sibling keyword's diagnostic out with it.
        let negation = meta.validation_applicators().not.as_deref();
        let not_admits_everything = negation.is_some_and(schema_admits_everything);
        if negation.is_some_and(|schema| {
            !not_admits_everything && !matches!(schema, SchemaNode::Never { .. })
        }) {
            self.sink.push(self.warning_diagnostic(
                CODE_UNAPPLIED_NARROWING,
                node.doc_id,
                &append_pointer(&node.pointer, "not"),
                "schema keyword 'not' narrows validation but its constraint is not applied to the emitted type; the validators artifact enforces it instead",
            ));
        }
        if object
            .get("enum")
            .and_then(Value::as_array)
            .is_some_and(Vec::is_empty)
            && !(self.version == OasVersion::V3_0
                && object.get("$ref").and_then(Value::as_str).is_some())
        {
            let pointer = append_pointer(&node.pointer, "enum");
            let message = match self.version {
                OasVersion::V3_0 => "enum must contain at least one member in OpenAPI 3.0 (MUST)",
                OasVersion::V3_1 | OasVersion::V3_2 => {
                    "enum should contain at least one member in OpenAPI 3.1 or later (SHOULD); the schema admits no value and is lowered to never"
                }
            };
            let diagnostic = match self.version {
                OasVersion::V3_0 => {
                    self.input_diagnostic(CODE_ENUM_RULE_14, node.doc_id, &pointer, message)
                }
                OasVersion::V3_1 | OasVersion::V3_2 => {
                    self.warning_diagnostic(CODE_ENUM_RULE_14, node.doc_id, &pointer, message)
                }
            };
            self.sink.push(diagnostic);
            // Reported here so it keeps its place in the sink, but lowered by the caller once the
            // dispatch has parsed the rest of the object. Returning `Never` from inside the dispatch
            // is what let `{ enum: [], oneOf: "invalid" }` generate at exit 0: the malformed sibling
            // was never reached, so it was never diagnosed. Emptiness is a statement about the
            // instances a schema admits, not a licence to stop reading the document.
            self.admits_no_instance = true;
        }
        // Every 3.1-only keyword on the object is reported, not just the first one found. Each is
        // an independent constraint the emitted type drops, and on a node that keeps its siblings
        // an unreported keyword leaves no trace at all on the types surface. This mirrors the 3.1
        // loop below, which already reports each of its keywords.
        let mut dialect_unsupported = None;
        if self.version == OasVersion::V3_0 {
            for keyword in [
                "const",
                "prefixItems",
                "dependentRequired",
                "propertyNames",
                "patternProperties",
                "contains",
                "minContains",
                "maxContains",
                "dependentSchemas",
            ] {
                if object.contains_key(keyword) {
                    self.sink.push(self.unsupported_diagnostic(
                        node.doc_id,
                        &append_pointer(&node.pointer, keyword),
                        format!(
                            "schema keyword '{keyword}' requires OpenAPI 3.1 and is dropped from \
                             the emitted type; the schema widens to unknown only where no representable sibling remains"
                        ),
                    ));
                    dialect_unsupported.get_or_insert(keyword);
                }
            }
            // Reported alongside whatever the loop found rather than only in its absence. A `type`
            // array is what decides the widening, so a schema carrying both would otherwise name
            // the other keyword as the sole cause and carry its promise that a representable
            // sibling is kept — while this node widened whole, and because of the array.
            if object.get("type").is_some_and(Value::is_array) {
                self.sink.push(
                    self.unsupported_diagnostic(
                        node.doc_id,
                        &append_pointer(&node.pointer, "type"),
                        "schema keyword 'type array' requires OpenAPI 3.1 and widens the schema \
                         to unknown"
                            .to_owned(),
                    ),
                );
                dialect_unsupported.get_or_insert("type array");
            }
        }
        if let Some(keyword) = dialect_unsupported {
            // A `type` array is not a droppable conjunct but the type declaration itself, so the
            // sibling guard below would find it and preserve a `type` no 3.0 path lowers. That
            // shape keeps widening whole, and names the array rather than whichever keyword
            // happened to be found first.
            if object.get("type").is_some_and(Value::is_array) {
                return SchemaNode::Unknown {
                    reason: "OpenAPI 3.0 does not support type array".to_owned(),
                    meta,
                };
            }
            // A 3.1-only keyword is one conjunct of the schema object like any other, so drop that
            // conjunct and keep the representable siblings. `unknown` is the maximally imprecise
            // widening; the siblings widen in the same direction while staying strictly closer to
            // the declared type. Without a representable sibling there is nothing left to keep.
            if !object.contains_key("$ref")
                && !object.contains_key("allOf")
                && !object.contains_key("oneOf")
                && !object.contains_key("anyOf")
                && !has_typed_or_constraint_content(object, self.version)
            {
                return SchemaNode::Unknown {
                    reason: format!("OpenAPI 3.0 does not support {keyword}"),
                    meta,
                };
            }
        }
        if self.version >= OasVersion::V3_1 {
            for keyword in [
                "contains",
                "minContains",
                "maxContains",
                "dependentSchemas",
                "if",
                "then",
                "else",
                "unevaluatedProperties",
                "unevaluatedItems",
            ] {
                if object.contains_key(keyword) {
                    self.sink.push(self.unsupported_diagnostic(
                        node.doc_id,
                        &append_pointer(&node.pointer, keyword),
                        format!(
                            "schema keyword '{keyword}' has no faithful TypeScript representation \
                             and is dropped from the emitted type; the schema widens to unknown \
                             only where no representable sibling remains"
                        ),
                    ));
                }
            }
        }
        if self.version == OasVersion::V3_0
            && let Some(keyword) = [
                "if",
                "then",
                "else",
                "unevaluatedProperties",
                "unevaluatedItems",
                "additionalItems",
            ]
            .into_iter()
            .find(|keyword| object.contains_key(*keyword))
        {
            self.sink.push(self.unsupported_diagnostic(
                node.doc_id,
                &append_pointer(&node.pointer, keyword),
                format!(
                    "unsupported schema keyword '{keyword}' is dropped from the emitted type; \
                     the schema widens to unknown only where no representable sibling remains"
                ),
            ));
            if !object.contains_key("$ref")
                && !object.contains_key("allOf")
                && !object.contains_key("oneOf")
                && !object.contains_key("anyOf")
                && !has_typed_or_constraint_content(object, self.version)
            {
                return SchemaNode::Unknown {
                    reason: format!("unsupported keyword {keyword}"),
                    meta,
                };
            }
        }
        // A dynamic reference is an applicator, exactly like `$ref`, so it counts as one piece of
        // the conjunction below. Under 3.0 it is not a keyword at all and falls through to the
        // unsupported path instead.
        let dynamic = if self.version >= OasVersion::V3_1 {
            DYNAMIC_REF_KEYWORDS
                .iter()
                .find_map(|keyword| object.get(*keyword).map(|value| (*keyword, value)))
        } else {
            None
        };
        // Unsupported keywords are conjuncts like every other keyword on a schema object, so drop
        // only that unrepresentable conjunct while preserving any representable siblings. Without
        // a representable sibling, dropping it would widen the schema to `Any`; retain `Unknown` to
        // record the imprecision reported by the diagnostic.
        if let Some(keyword) = DYNAMIC_REF_KEYWORDS
            .iter()
            .find(|keyword| dynamic.is_none() && object.contains_key(**keyword))
        {
            self.sink.push(self.unsupported_diagnostic(
                node.doc_id,
                &append_pointer(&node.pointer, keyword),
                format!(
                    "unsupported schema keyword '{keyword}' is dropped from the emitted type; \
                     the schema widens to unknown only where no representable sibling remains"
                ),
            ));
            if !object.contains_key("$ref")
                && !object.contains_key("allOf")
                && !object.contains_key("oneOf")
                && !object.contains_key("anyOf")
                && !has_typed_or_constraint_content(object, self.version)
            {
                return SchemaNode::Unknown {
                    reason: format!("unsupported keyword {keyword}"),
                    meta,
                };
            }
        }
        // JSON Schema (both dialects) applies every keyword on one schema object conjunctively.
        // Detect how many independent "pieces" the object carries; the historical dispatch below
        // picks exactly one and silently drops the rest, which is only correct when there is at
        // most one piece.
        let ref_str = object.get("$ref").and_then(Value::as_str);
        let has_ref = ref_str.is_some();
        let has_allof = object.contains_key("allOf");
        let has_oneof = object.contains_key("oneOf");
        let has_anyof = object.contains_key("anyOf");
        // Only an applicator sibling can push a typed/constraint object to two pieces (the
        // conjunction path) or onto a 3.0 `$ref`'s sibling warning; a plain typed leaf never
        // consumes `has_typed`, so short-circuit past the content scan when no applicator is present.
        let has_dynamic = dynamic.is_some();
        let has_typed = (has_ref || has_allof || has_oneof || has_anyof || has_dynamic)
            && has_typed_or_constraint_content(object, self.version);
        let piece_count = usize::from(has_ref)
            + usize::from(has_allof)
            + usize::from(has_oneof)
            + usize::from(has_anyof)
            + usize::from(has_dynamic)
            + usize::from(has_typed);

        // OpenAPI 3.0 substitutes a Reference Object for the whole schema, so `$ref` wins outright
        // and every sibling keyword is dropped (unchanged semantics). A structural or constraint
        // sibling is almost always an authoring mistake — the author expected composition — so warn
        // and point at how to compose; pure-annotation siblings on a ref are legitimate and silent.
        if self.version == OasVersion::V3_0
            && let Some(reference) = ref_str
        {
            if has_allof || has_oneof || has_anyof || has_typed {
                self.sink.push(self.warning_diagnostic(
                    CODE_REF_SIBLINGS,
                    node.doc_id,
                    &node.pointer,
                    "$ref ignores sibling keyword(s) in OpenAPI 3.0; move them under allOf to compose",
                ));
            }
            meta.validation_applicators = None;
            return self.parse_schema_ref(node, reference, meta);
        }

        if piece_count >= 2 {
            return self.lower_conjunction(node, object, meta, has_typed, dynamic);
        }

        // piece_count <= 1: exactly the historical single-interpretation dispatch. Every existing
        // fixture parses through here unchanged — the determinism guard.
        if let Some(reference) = ref_str {
            return self.parse_schema_ref(node, reference, meta);
        }
        if let Some((keyword, value)) = dynamic {
            return self.parse_dynamic_ref(node, keyword, value, meta);
        }
        if let Some(branches) = object.get("allOf") {
            return SchemaNode::AllOf {
                branches: self.parse_schema_array(node, "allOf", branches),
                meta,
            };
        }
        if let Some(branches) = object.get("oneOf") {
            return SchemaNode::OneOf {
                branches: self.parse_schema_array(node.clone(), "oneOf", branches),
                discriminator: self
                    .parse_discriminator(node, object.get("discriminator"))
                    .map(Box::new),
                meta,
            };
        }
        if let Some(branches) = object.get("anyOf") {
            // Clone the node only to parse a discriminator that is actually present: an `anyOf`
            // without one — the overwhelming majority — keeps its pre-discriminator zero-clone cost.
            let discriminator = object
                .get("discriminator")
                .and_then(|value| self.parse_discriminator(node.clone(), Some(value)))
                .map(Box::new);
            return SchemaNode::AnyOf {
                branches: self.parse_schema_array(node, "anyOf", branches),
                discriminator,
                meta,
            };
        }
        if self.version >= OasVersion::V3_1 && object.contains_key("prefixItems") {
            return self.parse_tuple(node, object, meta);
        }
        self.parse_typed_schema(node, object, meta)
    }

    /// Lowers a schema object carrying two or more of {`$ref`, `allOf`, `oneOf`, `anyOf`,
    /// typed/constraint content} into a synthetic `AllOf` conjunction — the fix for the historical
    /// dispatch silently keeping one interpretation and dropping the rest. Branch order is
    /// deterministic so regenerated output stays stable: the `$ref` piece, then the flattened
    /// `allOf` branches (no nested `AllOf`-in-`AllOf`), then the `oneOf`, `anyOf`, and finally the
    /// typed/tuple piece. The typed piece is parsed by the existing `parse_typed_schema`/`parse_tuple`
    /// paths, which turns sibling `properties`/`type`/constraints into a real conjunction branch.
    /// Reached only when `piece_count >= 2`; the OpenAPI 3.0 `$ref`-wins rule is handled by the
    /// caller, so a `$ref` piece here is always OpenAPI 3.1.
    fn lower_conjunction(
        &mut self,
        node: NodeView<'graph>,
        object: &'graph Map<String, Value>,
        meta: SchemaMeta,
        has_typed: bool,
        dynamic: Option<(&'static str, &'graph Value)>,
    ) -> SchemaNode {
        let (mut wrapper_meta, typed_meta) = meta.split_for_conjunction();
        let mut branches = Vec::new();
        if let Some(reference) = object.get("$ref").and_then(Value::as_str) {
            branches.push(self.parse_schema_ref(
                node.clone(),
                reference,
                minimal_conjunction_meta(&wrapper_meta.source),
            ));
        }
        if let Some((keyword, value)) = dynamic {
            branches.push(self.parse_dynamic_ref(
                node.clone(),
                keyword,
                value,
                minimal_conjunction_meta(&wrapper_meta.source),
            ));
        }
        if let Some(value) = object.get("allOf") {
            branches.extend(self.parse_schema_array(node.clone(), "allOf", value));
        }
        // The discriminator attaches to a single branch so its proof runs once. oneOf is the
        // conventional carrier, so when both applicators coexist only oneOf takes it; anyOf carries
        // it only in the absence of a oneOf piece.
        let has_one_of = object.contains_key("oneOf");
        if let Some(value) = object.get("oneOf") {
            branches.push(SchemaNode::OneOf {
                branches: self.parse_schema_array(node.clone(), "oneOf", value),
                discriminator: self
                    .parse_discriminator(node.clone(), object.get("discriminator"))
                    .map(Box::new),
                meta: minimal_conjunction_meta(&wrapper_meta.source),
            });
        }
        if let Some(value) = object.get("anyOf") {
            branches.push(SchemaNode::AnyOf {
                branches: self.parse_schema_array(node.clone(), "anyOf", value),
                discriminator: if has_one_of {
                    None
                } else {
                    self.parse_discriminator(node.clone(), object.get("discriminator"))
                        .map(Box::new)
                },
                meta: minimal_conjunction_meta(&wrapper_meta.source),
            });
        }
        if has_typed {
            let typed = if self.version >= OasVersion::V3_1 && object.contains_key("prefixItems") {
                self.parse_tuple(node, object, typed_meta)
            } else {
                self.parse_typed_schema(node, object, typed_meta)
            };
            branches.push(typed);
        } else {
            // The split parks the rejected keywords and the narrowing applicators on the typed
            // half, which is not emitted here, so without this they leave the tree with it. Both
            // describe the whole schema object rather than one of its pieces. Losing the rejected
            // keywords lets the validators artifact ship a complete-looking check for a constraint
            // it cannot express; losing the applicators drops the check the `propertyNames`
            // diagnostic promises is emitted instead, and stops a `not` that admits everything from
            // lowering the node to `never`.
            wrapper_meta.rejected_validation_keywords = typed_meta.rejected_validation_keywords;
            if let Some(typed_applicators) = typed_meta.validation_applicators {
                let mut applicators = wrapper_meta
                    .validation_applicators
                    .map_or_else(ValidationApplicators::default, |boxed| *boxed);
                // The two halves carry disjoint fields: the split hands `unevaluated*` to the
                // wrapper and everything below to the typed branch.
                applicators.not = typed_applicators.not;
                applicators.property_names = typed_applicators.property_names;
                applicators.pattern_properties = typed_applicators.pattern_properties;
                applicators.contains = typed_applicators.contains;
                applicators.dependent_schemas = typed_applicators.dependent_schemas;
                applicators.conditional = typed_applicators.conditional;
                wrapper_meta.validation_applicators = box_if_populated(applicators);
            }
        }
        SchemaNode::AllOf {
            branches,
            meta: wrapper_meta,
        }
    }

    /// Lowers `$dynamicRef` or `$recursiveRef` into an ordinary reference wherever the target is
    /// the same on every evaluation path, and refuses where it is not.
    ///
    /// Most of the work is deciding which of those two it is, and the loader already did it. What
    /// is left here is the one case the specs leave open: a `$recursiveRef: "#"` inside an OpenAPI
    /// document that declares no `$id` resolves to the document root, which is the OpenAPI Object
    /// and not a schema — "a reference target under a known keyword, for which the value is known
    /// not to be a schema, results in undefined behavior" (2020-12 §9.4.2). Rather than leave it
    /// undefined, re-target to the nearest enclosing `$recursiveAnchor: true`. That is what the
    /// keyword is written to mean, it is the only reading under which the document says anything,
    /// and no conforming extension of it is expressible anyway: `$recursiveRef` may only be `"#"`,
    /// which can address nothing but a resource root.
    fn parse_dynamic_ref(
        &mut self,
        node: NodeView<'graph>,
        keyword: &str,
        value: &Value,
        mut meta: SchemaMeta,
    ) -> SchemaNode {
        let keyword_pointer = append_pointer(&node.pointer, keyword);
        let Some(reference) = value.as_str() else {
            self.shape_error(
                node.doc_id,
                &keyword_pointer,
                format!("{keyword} must be a string"),
            );
            return SchemaNode::Unknown {
                reason: format!("{keyword} is not a string"),
                meta,
            };
        };
        let resolution = if keyword == "$recursiveRef" {
            if reference != "#" {
                self.sink.push(self.input_diagnostic(
                    CODE_RECURSIVE_REF_VALUE,
                    node.doc_id,
                    &keyword_pointer,
                    format!("$recursiveRef is defined only for the value '#', not '{reference}'"),
                ));
                return SchemaNode::Unknown {
                    reason: format!("unsupported $recursiveRef value {reference}"),
                    meta,
                };
            }
            self.graph.resolve_recursive_ref(node.doc_id, &node.pointer)
        } else {
            self.graph
                .resolve_dynamic_ref(node.doc_id, &node.pointer, reference)
        };
        match resolution {
            Ok(DynamicResolution::Pinned(target)) => {
                self.schema_ref_node(target.doc_id, target.json_pointer, meta)
            }
            // Bookending failed, so the keyword is identical to `$ref` and takes the same path.
            Ok(DynamicResolution::Plain) => self.parse_schema_ref(node, reference, meta),
            Ok(DynamicResolution::NonSchemaRoot) => match self.enclosing_recursive_anchor(&node) {
                Some(pointer) => self.schema_ref_node(node.doc_id, pointer, meta),
                None => {
                    self.sink.push(self.input_diagnostic(
                        CODE_RECURSIVE_REF_TARGET,
                        node.doc_id,
                        &keyword_pointer,
                        "$recursiveRef resolves to the OpenAPI Object, which is not a schema, \
                             and no enclosing schema declares '$recursiveAnchor: true'",
                    ));
                    SchemaNode::Unknown {
                        reason: "unresolved $recursiveRef".to_owned(),
                        meta,
                    }
                }
            },
            Ok(DynamicResolution::PathDependent {
                declaring_resources,
            }) => {
                self.sink.push(self.warning_diagnostic(
                    CODE_DYNAMIC_SCOPE,
                    node.doc_id,
                    &keyword_pointer,
                    format!(
                        "{keyword} target depends on the evaluation path because \
                         {declaring_resources} schema resources declare the anchor it names; \
                         widened to unknown"
                    ),
                ));
                // The types artifact may keep the approximation with its warning; the validators
                // artifact may not, and this is what makes it refuse.
                meta.rejected_validation_keywords.push(keyword.to_owned());
                SchemaNode::Unknown {
                    reason: format!("path-dependent {keyword}"),
                    meta,
                }
            }
            Err(diagnostic) => {
                self.sink.push(diagnostic);
                self.sink.push(self.input_diagnostic(
                    CODE_RECURSIVE_REF_TARGET,
                    node.doc_id,
                    &keyword_pointer,
                    format!("schema reference '{reference}' could not be resolved"),
                ));
                SchemaNode::Unknown {
                    reason: format!("unresolved reference {reference}"),
                    meta,
                }
            }
        }
    }

    /// Finds the nearest schema object enclosing `node` — `node` itself included — that carries
    /// `$recursiveAnchor: true`.
    fn enclosing_recursive_anchor(&self, node: &NodeView<'graph>) -> Option<String> {
        let mut pointer = node.pointer.as_str();
        loop {
            let anchored = self
                .graph
                .node_at(node.doc_id, pointer)
                .and_then(|found| found.value.get("$recursiveAnchor").and_then(Value::as_bool))
                .unwrap_or(false);
            if anchored {
                return Some(pointer.to_owned());
            }
            let cut = pointer.rfind('/')?;
            pointer = &pointer[..cut];
        }
    }

    fn schema_ref_node(
        &mut self,
        doc_id: DocId,
        json_pointer: String,
        meta: SchemaMeta,
    ) -> SchemaNode {
        if doc_id == self.graph.entry().id && !is_root_component_pointer(&json_pointer) {
            self.entry_defs_referenced = true;
        }
        SchemaNode::Ref {
            target: SchemaRef {
                source_id: self.source_id(doc_id).to_owned(),
                json_pointer,
            },
            meta,
        }
    }

    fn parse_schema_ref(
        &mut self,
        node: NodeView<'graph>,
        reference: &str,
        meta: SchemaMeta,
    ) -> SchemaNode {
        match self
            .graph
            .resolve_from(node.doc_id, &node.pointer, reference)
        {
            Ok(target) => self.schema_ref_node(target.doc_id, target.json_pointer, meta),
            Err(diagnostic) => {
                self.sink.push(diagnostic);
                self.sink.push(
                    Diagnostic::input(
                        CODE_RECURSIVE_REF_TARGET,
                        format!("schema reference '{reference}' could not be resolved"),
                    )
                    .with_source(self.source_id(node.doc_id))
                    .with_json_pointer(&node.pointer),
                );
                SchemaNode::Unknown {
                    reason: format!("unresolved reference {reference}"),
                    meta,
                }
            }
        }
    }

    fn parse_schema_array(
        &mut self,
        parent: NodeView<'graph>,
        key: &str,
        value: &'graph Value,
    ) -> Vec<SchemaNode> {
        let pointer = append_pointer(&parent.pointer, key);
        let Some(values) = value.as_array() else {
            self.shape_error(parent.doc_id, &pointer, format!("{key} must be an array"));
            return Vec::new();
        };
        values
            .iter()
            .enumerate()
            .map(|(index, value)| {
                let child = append_pointer_index(&pointer, index);
                self.parse_schema(NodeView {
                    doc_id: parent.doc_id,
                    pointer: child,
                    value,
                })
            })
            .collect()
    }

    fn parse_discriminator(
        &mut self,
        parent: NodeView<'graph>,
        value: Option<&'graph Value>,
    ) -> Option<Discriminator> {
        let value = value?;
        let pointer = append_pointer(&parent.pointer, "discriminator");
        let object = value.as_object()?;
        let property_name = object.get("propertyName")?.as_str()?.to_owned();
        let mut mapping = Vec::new();
        if let Some(entries) = object.get("mapping").and_then(Value::as_object) {
            for (key, value) in entries {
                match value.as_str() {
                    Some(value) => mapping.push((key.clone(), self.mapping_target(&parent, value))),
                    // Dropped either way; the discriminator never shapes the union. Diagnosing it
                    // keeps a malformed value from being quieter than a dangling one (OASTS4204).
                    None => self.sink.push(self.warning_diagnostic(
                        CODE_MAPPING_VALUE_SHAPE,
                        parent.doc_id,
                        &pointer,
                        format!(
                            "discriminator mapping value for '{key}' is not a string; the entry is dropped and contributes no tag"
                        ),
                    )),
                }
            }
        }
        let default_mapping = match object.get("defaultMapping") {
            None => None,
            Some(_) if self.version < OasVersion::V3_2 => {
                self.sink.push(self.unsupported_diagnostic(
                    parent.doc_id,
                    &append_pointer(&pointer, "defaultMapping"),
                    "discriminator 'defaultMapping' requires OpenAPI 3.2 and is ignored",
                ));
                None
            }
            Some(Value::String(target)) => Some(self.mapping_target(&parent, target)),
            Some(_) => {
                self.sink.push(self.warning_diagnostic(
                    CODE_MAPPING_VALUE_SHAPE,
                    parent.doc_id,
                    &append_pointer(&pointer, "defaultMapping"),
                    "discriminator defaultMapping is not a string; it is dropped and selects no schema",
                ));
                None
            }
        };
        let parent_requires = parent
            .value
            .get("required")
            .and_then(Value::as_array)
            .is_some_and(|required| {
                required
                    .iter()
                    .any(|name| name.as_str() == Some(property_name.as_str()))
            });
        Some(Discriminator {
            property_name,
            mapping,
            default_mapping,
            parent_requires,
            source: self.source(parent.doc_id, &pointer),
        })
    }

    /// Resolves a discriminator `mapping` or `defaultMapping` value written in the schema `parent`.
    ///
    /// A value that is a valid component name names a schema under the declaring document's `components/schemas`, as OpenAPI 3.2 §4.25.3 recommends for one that could also be read as a relative URI reference.
    /// Any other value is a URI reference, resolved exactly as a `$ref` written beside the discriminator would be: against the base in force there, which a `$self` or an enclosing `$id` sets, and through the same registry of claimed URIs.
    fn mapping_target(&self, parent: &NodeView<'graph>, value: &str) -> MappingTarget {
        let component = append_pointer("/components/schemas", value);
        let component_key = !value.is_empty()
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'));
        // A key outside the component-name pattern still names a component the document declares under it.
        let schema = if component_key
            || (!value.contains('#') && self.graph.node_at(parent.doc_id, &component).is_some())
        {
            Some(SchemaRef {
                source_id: self.source_id(parent.doc_id).to_owned(),
                json_pointer: component,
            })
        } else {
            self.graph
                .resolve_from(parent.doc_id, &parent.pointer, value)
                .ok()
                .map(|target| SchemaRef {
                    source_id: self.source_id(target.doc_id).to_owned(),
                    json_pointer: target.json_pointer,
                })
        };
        MappingTarget {
            value: value.to_owned(),
            schema,
        }
    }

    fn parse_typed_schema(
        &mut self,
        node: NodeView<'graph>,
        object: &'graph Map<String, Value>,
        mut meta: SchemaMeta,
    ) -> SchemaNode {
        if self.version >= OasVersion::V3_1
            && let Some(types) = object.get("type").and_then(Value::as_array)
        {
            let mut names = Vec::new();
            let finite = ParsedFinite::from_object(object, self.version);
            let mut domains = finite.declared.then(Vec::new);
            for value in types {
                let Some(name) = value.as_str() else {
                    return self.unsupported_schema(
                        node.doc_id,
                        &node.pointer,
                        "schema type arrays must contain strings",
                    );
                };
                match (domains.as_mut(), DeclaredType::from_name(name)) {
                    (Some(domains), Some(domain)) => domains.push(domain),
                    (_, None) => domains = None,
                    (None, Some(_)) => {}
                }
                if name == "null" {
                    meta.nullable = true;
                } else {
                    names.push(name);
                }
            }
            let filtered = match (domains, finite.declared) {
                (Some(domains), true) => {
                    let display = types
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(" | ");
                    self.filter_finite_values(&node, finite, &domains, &display, false, &mut meta)
                }
                (Some(_), false) | (None, _) => DomainFilter {
                    finite,
                    unsatisfiable: false,
                },
            };
            if meta.nullable {
                meta.nullable = finite_constraints_admit(&filtered.finite, PrimitiveType::Null);
            }
            if filtered.unsatisfiable {
                meta.nullable = false;
                return SchemaNode::Never { meta };
            }
            if names.is_empty() {
                meta.nullable = false;
                return self.parse_type_name(node, object, "null", filtered.finite, meta);
            }
            if names.len() == 1 {
                return self.parse_type_name(node, object, names[0], filtered.finite, meta);
            }
            let branches = names
                .into_iter()
                .filter_map(|name| {
                    let branch_meta = SchemaMeta {
                        source: meta.source.clone(),
                        numeric_constraints: meta.numeric_constraints.clone(),
                        string_constraints: meta.string_constraints.clone(),
                        array_constraints: meta.array_constraints.clone(),
                        object_constraints: meta.object_constraints.clone(),
                        ..SchemaMeta::default()
                    };
                    let ty = match name {
                        "string" => PrimitiveType::String,
                        "number" => PrimitiveType::Number,
                        "integer" => PrimitiveType::Integer,
                        "boolean" => PrimitiveType::Boolean,
                        _ => {
                            self.sink.push(self.unsupported_diagnostic(
                                node.doc_id,
                                &append_pointer(&node.pointer, "type"),
                                format!(
                                    "non-primitive type '{name}' in a type array becomes unknown"
                                ),
                            ));
                            return Some(SchemaNode::Unknown {
                                reason: format!("non-primitive type '{name}' in a type array"),
                                meta: branch_meta,
                            });
                        }
                    };
                    let finite = filtered.finite.for_primitive(ty)?;
                    Some(self.parse_primitive(object, ty, finite, branch_meta))
                })
                .collect();
            return SchemaNode::AnyOf {
                branches,
                discriminator: None,
                meta,
            };
        }
        if let Some(ty) = object.get("type").and_then(Value::as_str) {
            let finite = ParsedFinite::from_object(object, self.version);
            let Some(domain) = DeclaredType::from_name(ty) else {
                return self.parse_type_name(node, object, ty, finite, meta);
            };
            let nullable = self.version == OasVersion::V3_0
                && object
                    .get("nullable")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
            let filtered =
                self.filter_finite_values(&node, finite, &[domain], ty, nullable, &mut meta);
            if filtered.unsatisfiable {
                let mut never_meta = meta.clone();
                never_meta.nullable = false;
                let _discarded = self.parse_type_name(node, object, ty, filtered.finite, meta);
                return SchemaNode::Never { meta: never_meta };
            }
            return self.parse_type_name(node, object, ty, filtered.finite, meta);
        }
        let finite = ParsedFinite::from_object(object, self.version);
        if object.contains_key("properties")
            || object.contains_key("additionalProperties")
            || (self.version >= OasVersion::V3_1 && object.contains_key("dependentRequired"))
        {
            return self.parse_object(node, object, finite, meta);
        }
        if object.contains_key("items") {
            return self.parse_array(node, object, finite, meta);
        }
        if object.contains_key("enum") || object.contains_key("const") {
            return SchemaNode::Finite {
                enum_values: finite.enum_values,
                const_value: finite.const_value,
                meta,
            };
        }
        SchemaNode::Any { meta }
    }

    fn filter_finite_values(
        &mut self,
        node: &NodeView<'graph>,
        mut finite: ParsedFinite,
        domains: &[DeclaredType],
        declared_type: &str,
        nullable: bool,
        meta: &mut SchemaMeta,
    ) -> DomainFilter {
        let track_extension_indices = meta.enum_extensions.is_some();
        let mut retained_indices: Option<Vec<usize>> = None;
        let mut original_enum_len = None;
        let mut enum_became_empty = false;
        if let Some(mut values) = finite.enum_values.take() {
            let original_len = values.len();
            original_enum_len = Some(original_len);
            let mut index = 0;
            values.retain(|value| {
                let retained = value_in_declared_domain(value, domains, nullable);
                if retained {
                    if let Some(indices) = &mut retained_indices {
                        indices.push(index);
                    }
                } else {
                    if track_extension_indices && retained_indices.is_none() {
                        retained_indices = Some((0..index).collect());
                    }
                    self.sink.push(self.warning_diagnostic(
                        CODE_ENUM_RULE_14,
                        node.doc_id,
                        &node.pointer,
                        format!(
                            "enum member {} is outside declared type {declared_type} and can never validate; it is dropped from the generated type and validator",
                            compact_json(value)
                        ),
                    ));
                }
                index += 1;
                retained
            });
            enum_became_empty = original_len > 0 && values.is_empty();
            finite.enum_values = Some(values);
            if enum_became_empty {
                self.sink.push(self.warning_diagnostic(
                    CODE_ENUM_RULE_14,
                    node.doc_id,
                    &node.pointer,
                    format!(
                        "all enum members are outside declared type {declared_type}; the schema admits no value and is lowered to never"
                    ),
                ));
            }
        }

        let const_outside = finite
            .const_value
            .as_ref()
            .is_some_and(|value| !value_in_declared_domain(value, domains, nullable));
        if const_outside && let Some(value) = finite.const_value.take() {
            self.sink.push(self.warning_diagnostic(
                CODE_ENUM_RULE_14,
                node.doc_id,
                &node.pointer,
                format!(
                    "const value {} is outside declared type {declared_type} and can never validate; the schema admits no value and is lowered to never",
                    compact_json(&value)
                ),
            ));
        }

        let unsatisfiable = enum_became_empty || const_outside;
        if unsatisfiable && track_extension_indices && original_enum_len.is_some() {
            retained_indices = Some(Vec::new());
        }
        if let (Some(original_len), Some(indices)) = (original_enum_len, retained_indices) {
            retain_enum_extensions(meta, original_len, &indices);
        }
        DomainFilter {
            finite,
            unsatisfiable,
        }
    }

    fn parse_type_name(
        &mut self,
        node: NodeView<'graph>,
        object: &'graph Map<String, Value>,
        ty: &str,
        finite: ParsedFinite,
        meta: SchemaMeta,
    ) -> SchemaNode {
        match ty {
            "string" => self.parse_primitive(object, PrimitiveType::String, finite, meta),
            "number" => self.parse_primitive(object, PrimitiveType::Number, finite, meta),
            "integer" => self.parse_primitive(object, PrimitiveType::Integer, finite, meta),
            "boolean" => self.parse_primitive(object, PrimitiveType::Boolean, finite, meta),
            "null" if self.version >= OasVersion::V3_1 => {
                self.parse_primitive(object, PrimitiveType::Null, finite, meta)
            }
            "object" => self.parse_object(node, object, finite, meta),
            "array" => self.parse_array(node, object, finite, meta),
            _ => {
                self.sink.push(self.unsupported_diagnostic(
                    node.doc_id,
                    &append_pointer(&node.pointer, "type"),
                    format!("unsupported schema type '{ty}' becomes unknown"),
                ));
                SchemaNode::Unknown {
                    reason: format!("unsupported type {ty}"),
                    meta,
                }
            }
        }
    }

    fn parse_primitive(
        &self,
        object: &Map<String, Value>,
        ty: PrimitiveType,
        finite: ParsedFinite,
        meta: SchemaMeta,
    ) -> SchemaNode {
        SchemaNode::Primitive {
            ty,
            format: object
                .get("format")
                .and_then(Value::as_str)
                .map(str::to_owned),
            enum_values: finite.enum_values,
            const_value: finite.const_value,
            meta,
        }
    }

    /// The `enum`/`const` finite constraint carried by object/array/tuple schemas, `None` when the
    /// object declares neither. `const` is read only in OpenAPI 3.1 (3.0 has no `const` keyword).
    fn parse_finite_constraint(&self, finite: ParsedFinite) -> Option<Box<FiniteConstraint>> {
        finite.declared.then(|| {
            Box::new(FiniteConstraint {
                enum_values: finite.enum_values,
                const_value: finite.const_value,
            })
        })
    }

    fn parse_object(
        &mut self,
        node: NodeView<'graph>,
        object: &'graph Map<String, Value>,
        finite: ParsedFinite,
        meta: SchemaMeta,
    ) -> SchemaNode {
        let finite = self.parse_finite_constraint(finite);
        let required_values = object
            .get("required")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let required = required_values
            .iter()
            .filter_map(Value::as_str)
            .collect::<HashSet<_>>();
        let raw_properties = object.get("properties").and_then(Value::as_object);
        let properties = raw_properties
            .map(|properties| {
                let properties_pointer = append_pointer(&node.pointer, "properties");
                properties
                    .iter()
                    .map(|(name, value)| {
                        let pointer = append_pointer(&properties_pointer, name);
                        let schema = self.parse_schema(NodeView {
                            doc_id: node.doc_id,
                            pointer,
                            value,
                        });
                        let prop_meta = PropMeta {
                            required: required.contains(name.as_str()),
                            read_only: value
                                .get("readOnly")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                            write_only: value
                                .get("writeOnly")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                        };
                        (name.clone(), schema, prop_meta)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mut seen_required = HashSet::new();
        let mut extra_required = Vec::new();
        let required_pointer = append_pointer(&node.pointer, "required");
        for name in required_values.iter().filter_map(Value::as_str) {
            if seen_required.insert(name)
                && raw_properties.is_none_or(|properties| !properties.contains_key(name))
            {
                self.sink.push(self.warning_diagnostic(
                    CODE_PHANTOM_REQUIRED,
                    node.doc_id,
                    &required_pointer,
                    format!("required lists property '{name}' that is not defined in properties"),
                ));
                extra_required.push(name.to_owned());
            }
        }
        // `additionalProperties` is scoped by its siblings: it governs only the keys `properties`
        // and `patternProperties` did not already match. Under 3.0 the dialect has no
        // `patternProperties`, so dropping it hands `additionalProperties` a scope that just grew
        // to cover the keys the patterns used to own — and applying it unchanged would reject the
        // very values the patterns declare, leaving the emitted type narrower than the document.
        // Widening it to an open index signature keeps the object shape while staying on the wide
        // side of the truth, which whole-node widening also achieves but much less precisely.
        let rescoped_by_a_dropped_keyword =
            self.version == OasVersion::V3_0 && object.contains_key("patternProperties");
        let additional_properties = match object
            .get("additionalProperties")
            .filter(|_| !rescoped_by_a_dropped_keyword)
        {
            None | Some(Value::Bool(true)) => AdditionalProperties::Allowed(None),
            Some(Value::Bool(false)) => AdditionalProperties::Forbidden,
            Some(value) => {
                let pointer = append_pointer(&node.pointer, "additionalProperties");
                AdditionalProperties::Schema(Box::new(self.parse_schema(NodeView {
                    doc_id: node.doc_id,
                    pointer,
                    value,
                })))
            }
        };
        let dependent_required = if self.version >= OasVersion::V3_1 {
            collect_dependent_required(object)
        } else {
            Vec::new()
        };
        SchemaNode::Object {
            properties,
            additional_properties,
            dependent_required,
            finite,
            extra_required,
            meta,
        }
    }

    fn parse_array(
        &mut self,
        node: NodeView<'graph>,
        object: &'graph Map<String, Value>,
        finite: ParsedFinite,
        meta: SchemaMeta,
    ) -> SchemaNode {
        let finite = self.parse_finite_constraint(finite);
        let pointer = append_pointer(&node.pointer, "items");
        // `items` is scoped by `prefixItems`: it governs only the indices beyond the tuple prefix.
        // Under 3.0 the dialect has no `prefixItems`, so dropping it widens what `items` governs to
        // the whole array, and carrying the element type through unchanged would both reject the
        // values the prefix positions declare and accept arrays the prefix forbids. The element
        // widens to `unknown`, which stays an array type and stays wider than the document.
        let rescoped_by_a_dropped_keyword =
            self.version == OasVersion::V3_0 && object.contains_key("prefixItems");
        let items = match object
            .get("items")
            .filter(|_| !rescoped_by_a_dropped_keyword)
        {
            None => SchemaNode::Any {
                meta: SchemaMeta {
                    source: self.source(node.doc_id, &pointer),
                    ..SchemaMeta::default()
                },
            },
            Some(items) => self.parse_schema(NodeView {
                doc_id: node.doc_id,
                pointer,
                value: items,
            }),
        };
        SchemaNode::Array {
            items: Box::new(items),
            finite,
            meta,
        }
    }

    fn parse_tuple(
        &mut self,
        node: NodeView<'graph>,
        object: &'graph Map<String, Value>,
        mut meta: SchemaMeta,
    ) -> SchemaNode {
        let finite = ParsedFinite::from_object(object, self.version);
        let filtered = if finite.declared {
            match declared_value_domain(object) {
                // `nullable` cannot reach here: a tuple is only parsed under OpenAPI 3.1, where
                // nullability is a `null` member of the type array rather than a sibling keyword.
                Some((domains, display)) => {
                    self.filter_finite_values(&node, finite, &domains, &display, false, &mut meta)
                }
                None => DomainFilter {
                    finite,
                    unsatisfiable: false,
                },
            }
        } else {
            DomainFilter {
                finite,
                unsatisfiable: false,
            }
        };
        if self.version >= OasVersion::V3_1
            && object
                .get("type")
                .and_then(Value::as_array)
                .is_some_and(|types| types.iter().any(|value| value.as_str() == Some("null")))
        {
            meta.nullable = finite_constraints_admit(&filtered.finite, PrimitiveType::Null);
        }
        if filtered.unsatisfiable {
            meta.nullable = false;
        }
        let never_meta = filtered.unsatisfiable.then(|| meta.clone());
        let finite = self.parse_finite_constraint(filtered.finite);
        let prefix_pointer = append_pointer(&node.pointer, "prefixItems");
        let prefix_items = object
            .get("prefixItems")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .enumerate()
                    .map(|(index, item)| {
                        let pointer = append_pointer_index(&prefix_pointer, index);
                        self.parse_schema(NodeView {
                            doc_id: node.doc_id,
                            pointer,
                            value: item,
                        })
                    })
                    .collect()
            })
            .unwrap_or_else(|| {
                self.shape_error(node.doc_id, &prefix_pointer, "prefixItems must be an array");
                Vec::new()
            });
        let rest = match object.get("items") {
            None | Some(Value::Bool(true)) => TupleRest::Allowed,
            Some(Value::Bool(false)) => TupleRest::Forbidden,
            Some(value) => {
                let pointer = append_pointer(&node.pointer, "items");
                TupleRest::Schema(Box::new(self.parse_schema(NodeView {
                    doc_id: node.doc_id,
                    pointer,
                    value,
                })))
            }
        };
        let schema = SchemaNode::Tuple {
            prefix_items,
            rest,
            finite,
            meta,
        };
        match never_meta {
            Some(meta) => SchemaNode::Never { meta },
            None => schema,
        }
    }

    fn schema_meta(
        &mut self,
        node: &NodeView<'graph>,
        object: Option<&'graph Map<String, Value>>,
    ) -> SchemaMeta {
        let Some(object) = object else {
            return SchemaMeta {
                source: self.source(node.doc_id, &node.pointer),
                ..SchemaMeta::default()
            };
        };
        let content = schema_meta_content(object, self.version);
        if content == SchemaMetaContent::None {
            return SchemaMeta {
                source: self.source(node.doc_id, &node.pointer),
                ..SchemaMeta::default()
            };
        }
        let examples = match self.version {
            OasVersion::V3_0 => object.get("example").cloned().into_iter().collect(),
            OasVersion::V3_1 | OasVersion::V3_2 => match object.get("examples") {
                None => Vec::new(),
                Some(Value::Array(values)) => values.clone(),
                Some(_) => {
                    self.shape_error(
                        node.doc_id,
                        &append_pointer(&node.pointer, "examples"),
                        "schema examples must be an array in OpenAPI 3.1 or later",
                    );
                    Vec::new()
                }
            },
        };
        let mut meta = SchemaMeta {
            nullable: self.version == OasVersion::V3_0
                && object
                    .get("nullable")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            additional_properties_present: object.contains_key("additionalProperties"),
            items_present: object.contains_key("items"),
            read_only: object
                .get("readOnly")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            write_only: object
                .get("writeOnly")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            content_encoding: (self.version >= OasVersion::V3_1)
                .then(|| string_field(object, "contentEncoding"))
                .flatten(),
            byte_format: !object.contains_key("type")
                && object.get("format").and_then(Value::as_str) == Some("byte"),
            docs: SchemaDocs {
                title: string_field(object, "title"),
                description: string_field(object, "description"),
                deprecated: bool_field(object, "deprecated"),
                default: object.get("default").cloned(),
                examples,
                comment: string_field(object, "$comment"),
                constraints: Vec::new(),
            },
            enum_extensions: box_if_populated(EnumExtensionData {
                enum_varnames: object.get("x-enum-varnames").cloned(),
                enum_names: object.get("x-enumNames").cloned(),
                enum_descriptions: object.get("x-enum-descriptions").cloned(),
                enum_descriptions_camel: object.get("x-enumDescriptions").cloned(),
            }),
            source: self.source(node.doc_id, &node.pointer),
            ..SchemaMeta::default()
        };
        if content == SchemaMetaContent::Annotations {
            return meta;
        }
        let numeric_constraints = collect_numeric_constraints(object, self.version);
        // `collect_numeric_constraints` already dropped an invalid `multipleOf` (non-number, ≤ 0, or
        // outside the binary64 domain) from `multiple_of`, so a present keyword with no surviving
        // value is exactly the invalid case — diagnose it without re-deriving validity here.
        if object.contains_key("multipleOf") && numeric_constraints.multiple_of.is_none() {
            self.sink.push(
                Diagnostic::input(
                    CODE_MULTIPLE_OF,
                    "multipleOf must be a positive number within the binary64 domain",
                )
                .with_source(self.source_id(node.doc_id))
                .with_json_pointer(append_pointer(&node.pointer, "multipleOf")),
            );
        }
        let string_constraints = collect_string_constraints(object);
        let array_constraints = collect_array_constraints(object);
        let object_constraints = collect_object_constraints(object);
        meta.docs.constraints = collect_constraints(object, &numeric_constraints);
        let validation_applicators = if self.version == OasVersion::V3_0
            && object.contains_key("$ref")
        {
            ValidationApplicators::default()
        } else {
            let mut pattern_properties = Vec::new();
            if self.version >= OasVersion::V3_1
                && let Some(value) = object.get("patternProperties")
            {
                let pointer = append_pointer(&node.pointer, "patternProperties");
                if let Some(patterns) = value.as_object() {
                    let schema_valued_additional = object
                        .get("additionalProperties")
                        .is_some_and(|value| !value.is_boolean());
                    for (pattern, value) in patterns {
                        let type_key = (!schema_valued_additional)
                            .then(|| pattern_property_type_key(pattern))
                            .flatten();
                        if type_key.is_none() {
                            self.sink.push(self.unsupported_diagnostic(
                                    node.doc_id,
                                    &append_pointer(&pointer, pattern),
                                    format!(
                                        "patternProperties regex '{pattern}' has no faithful TypeScript index-signature representation and becomes unknown on the types surface"
                                    ),
                                ));
                        }
                        pattern_properties.push(PatternProperty {
                            pattern: pattern.clone(),
                            schema: self.parse_schema(NodeView {
                                doc_id: node.doc_id,
                                pointer: append_pointer(&pointer, pattern),
                                value,
                            }),
                            type_key,
                        });
                    }
                    pattern_properties.sort_unstable_by(|left, right| {
                        left.pattern.as_bytes().cmp(right.pattern.as_bytes())
                    });
                } else {
                    self.shape_error(node.doc_id, &pointer, "patternProperties must be an object");
                }
            }
            let min_contains = if self.version >= OasVersion::V3_1 {
                object.get("minContains").and_then(|value| {
                    value.as_u64().or_else(|| {
                        self.shape_error(
                            node.doc_id,
                            &append_pointer(&node.pointer, "minContains"),
                            "minContains must be a non-negative integer",
                        );
                        None
                    })
                })
            } else {
                None
            };
            let max_contains = if self.version >= OasVersion::V3_1 {
                object.get("maxContains").and_then(|value| {
                    value.as_u64().or_else(|| {
                        self.shape_error(
                            node.doc_id,
                            &append_pointer(&node.pointer, "maxContains"),
                            "maxContains must be a non-negative integer",
                        );
                        None
                    })
                })
            } else {
                None
            };
            let contains = (self.version >= OasVersion::V3_1)
                .then(|| object.get("contains"))
                .flatten()
                .map(|value| {
                    Box::new(ContainsApplicator {
                        schema: Box::new(self.parse_schema(NodeView {
                            doc_id: node.doc_id,
                            pointer: append_pointer(&node.pointer, "contains"),
                            value,
                        })),
                        min_contains,
                        max_contains,
                    })
                });
            let mut dependent_schemas = Vec::new();
            if self.version >= OasVersion::V3_1
                && let Some(value) = object.get("dependentSchemas")
            {
                let pointer = append_pointer(&node.pointer, "dependentSchemas");
                if let Some(dependencies) = value.as_object() {
                    dependent_schemas = dependencies
                        .iter()
                        .map(|(name, value)| {
                            (
                                name.clone(),
                                self.parse_schema(NodeView {
                                    doc_id: node.doc_id,
                                    pointer: append_pointer(&pointer, name),
                                    value,
                                }),
                            )
                        })
                        .collect();
                } else {
                    self.shape_error(node.doc_id, &pointer, "dependentSchemas must be an object");
                }
            }
            let conditional = (self.version >= OasVersion::V3_1)
                .then(|| object.get("if"))
                .flatten()
                .map(|value| {
                    Box::new(ConditionalApplicator {
                        condition: Box::new(self.parse_schema(NodeView {
                            doc_id: node.doc_id,
                            pointer: append_pointer(&node.pointer, "if"),
                            value,
                        })),
                        then_schema: object.get("then").map(|value| {
                            Box::new(self.parse_schema(NodeView {
                                doc_id: node.doc_id,
                                pointer: append_pointer(&node.pointer, "then"),
                                value,
                            }))
                        }),
                        else_schema: object.get("else").map(|value| {
                            Box::new(self.parse_schema(NodeView {
                                doc_id: node.doc_id,
                                pointer: append_pointer(&node.pointer, "else"),
                                value,
                            }))
                        }),
                    })
                });
            ValidationApplicators {
                not: object.get("not").map(|value| {
                    Box::new(self.parse_schema(NodeView {
                        doc_id: node.doc_id,
                        pointer: append_pointer(&node.pointer, "not"),
                        value,
                    }))
                }),
                property_names: (self.version >= OasVersion::V3_1)
                    .then(|| object.get("propertyNames"))
                    .flatten()
                    .map(|value| {
                        Box::new(self.parse_schema(NodeView {
                            doc_id: node.doc_id,
                            pointer: append_pointer(&node.pointer, "propertyNames"),
                            value,
                        }))
                    }),
                pattern_properties,
                contains,
                dependent_schemas,
                conditional,
                unevaluated_properties: (self.version >= OasVersion::V3_1)
                    .then(|| object.get("unevaluatedProperties"))
                    .flatten()
                    .map(|value| {
                        Box::new(self.parse_schema(NodeView {
                            doc_id: node.doc_id,
                            pointer: append_pointer(&node.pointer, "unevaluatedProperties"),
                            value,
                        }))
                    }),
                unevaluated_items: (self.version >= OasVersion::V3_1)
                    .then(|| object.get("unevaluatedItems"))
                    .flatten()
                    .map(|value| {
                        Box::new(self.parse_schema(NodeView {
                            doc_id: node.doc_id,
                            pointer: append_pointer(&node.pointer, "unevaluatedItems"),
                            value,
                        }))
                    }),
            }
        };
        meta.numeric_constraints = box_if_populated(numeric_constraints);
        meta.string_constraints = box_if_populated(string_constraints);
        meta.array_constraints = box_if_populated(array_constraints);
        meta.object_constraints = box_if_populated(object_constraints);
        meta.validation_applicators = box_if_populated(validation_applicators);
        // A dynamic reference is rejected only where it could not be pinned; `parse_dynamic_ref`
        // adds it then. Under 3.0 it is not a keyword, so it is rejected outright.
        //
        // `const`, `prefixItems` and `dependentRequired` are read only under 3.1, so under 3.0 they
        // are constraints the emitted check would silently omit. They belong here for the same
        // reason as the rest: the types artifact may keep an approximation with its warning, the
        // validators artifact may not.
        meta.rejected_validation_keywords = object
            .keys()
            .filter(|key| {
                self.version == OasVersion::V3_0
                    && (DYNAMIC_REF_KEYWORDS.contains(&key.as_str())
                        || matches!(
                            key.as_str(),
                            "const"
                                | "prefixItems"
                                | "dependentRequired"
                                | "propertyNames"
                                | "patternProperties"
                                | "contains"
                                | "minContains"
                                | "maxContains"
                                | "dependentSchemas"
                                | "if"
                                | "then"
                                | "else"
                                | "unevaluatedProperties"
                                | "unevaluatedItems"
                                | "additionalItems"
                        ))
            })
            .cloned()
            .collect();
        meta
    }

    fn resolve_object(&mut self, node: NodeView<'graph>, kind: &str) -> Option<NodeView<'graph>> {
        let object = node.value.as_object().or_else(|| {
            self.shape_error(
                node.doc_id,
                &node.pointer,
                format!("{kind} must be an object"),
            );
            None
        })?;
        let Some(reference) = object.get("$ref").and_then(Value::as_str) else {
            return Some(node);
        };
        match self.graph.resolve(node.doc_id, reference) {
            Ok(target)
                if target
                    .value
                    .as_object()
                    .and_then(|object| object.get("$ref"))
                    .and_then(Value::as_str)
                    .is_none() =>
            {
                return Some(NodeView {
                    doc_id: target.doc_id,
                    pointer: target.json_pointer,
                    value: target.value,
                });
            }
            Ok(_) => {}
            Err(diagnostic) => {
                self.sink.push(diagnostic);
                return None;
            }
        }
        let source_id = self.source_id(node.doc_id).to_owned();
        let pointer = node.pointer.clone();
        let result = follow_ref_chain(node, self.graph.max_ref_depth(), &mut |current| {
            let Some(reference) = current
                .value
                .as_object()
                .and_then(|object| object.get("$ref"))
                .and_then(Value::as_str)
            else {
                return RefChainStep::Done;
            };
            match self.graph.resolve(current.doc_id, reference) {
                Ok(target) => RefChainStep::Next {
                    member: RefChainMember {
                        doc_index: target.doc_id.index(),
                        pointer: target.json_pointer.clone(),
                    },
                    node: NodeView {
                        doc_id: target.doc_id,
                        pointer: target.json_pointer,
                        value: target.value,
                    },
                },
                Err(diagnostic) => RefChainStep::Fail(Box::new(diagnostic)),
            }
        });
        match result {
            Ok(node) => Some(node),
            Err(error) => {
                self.sink.push(ref_chain_failure_diagnostic(
                    kind,
                    self.graph.max_ref_depth(),
                    &source_id,
                    &pointer,
                    error,
                ));
                None
            }
        }
    }

    fn validate_path_parameters(
        &mut self,
        raw_path: &str,
        template: &[Segment],
        parameters: &[Param],
        node: &NodeView<'graph>,
    ) {
        let template_names = template
            .iter()
            .flat_map(|segment| segment.parts.iter())
            .filter_map(|part| match part {
                SegmentPart::Param(name) => Some(name.as_str()),
                SegmentPart::Literal(_) => None,
            })
            .collect::<HashSet<_>>();
        let declared_names = parameters
            .iter()
            .filter(|parameter| parameter.location == ParamLocation::Path)
            .map(|parameter| parameter.name.as_str())
            .collect::<HashSet<_>>();
        // Diagnostic order is observable output, and a `HashSet` iterates in an order that
        // depends on its hasher's per-instance seed — so emitting straight from `difference`
        // makes the sequence within one path vary run to run. Sort both differences first.
        let mut undeclared = template_names
            .difference(&declared_names)
            .copied()
            .collect::<Vec<_>>();
        undeclared.sort_unstable();
        for name in undeclared {
            self.path_parameter_error(
                node,
                format!("path '{raw_path}' template parameter '{name}' is not declared"),
            );
        }
        let mut absent = declared_names
            .difference(&template_names)
            .copied()
            .collect::<Vec<_>>();
        absent.sort_unstable();
        for name in absent {
            self.path_parameter_error(
                node,
                format!("path parameter '{name}' is declared but absent from '{raw_path}'"),
            );
        }
    }

    fn path_parameter_error(&mut self, node: &NodeView<'graph>, message: String) {
        self.sink.push(
            Diagnostic::input(CODE_PATH_PARAMETER, message)
                .with_source(self.source_id(node.doc_id))
                .with_json_pointer(&node.pointer),
        );
    }

    fn unsupported_schema(&mut self, doc_id: DocId, pointer: &str, reason: &str) -> SchemaNode {
        self.sink.push(self.unsupported_diagnostic(
            doc_id,
            pointer,
            format!("unsupported schema construct: {reason}; using unknown"),
        ));
        SchemaNode::Unknown {
            reason: reason.to_owned(),
            meta: SchemaMeta {
                source: self.source(doc_id, pointer),
                ..SchemaMeta::default()
            },
        }
    }

    fn shape_error(&mut self, doc_id: DocId, pointer: &str, message: impl Into<String>) {
        self.sink.push(
            Diagnostic::input(CODE_SHAPE, message)
                .with_source(self.source_id(doc_id))
                .with_json_pointer(pointer),
        );
    }

    fn input_diagnostic(
        &self,
        code: &'static str,
        doc_id: DocId,
        pointer: &str,
        message: impl Into<String>,
    ) -> Diagnostic {
        let source = self.source(doc_id, pointer);
        Diagnostic::input(code, message)
            .with_source(&source.source_id)
            .with_json_pointer(&source.json_pointer)
    }

    /// An input diagnostic downgraded to warning severity. Warnings report
    /// unsupported-but-tolerated constructs that drop out of generation without
    /// failing it; the severity downgrade lives here so every such site is identical.
    fn warning_diagnostic(
        &self,
        code: &'static str,
        doc_id: DocId,
        pointer: &str,
        message: impl Into<String>,
    ) -> Diagnostic {
        let mut diagnostic = self.input_diagnostic(code, doc_id, pointer, message);
        diagnostic.severity = Severity::Warning;
        diagnostic
    }

    fn unsupported_diagnostic(
        &self,
        doc_id: DocId,
        pointer: &str,
        message: impl Into<String>,
    ) -> Diagnostic {
        self.warning_diagnostic(CODE_UNSUPPORTED, doc_id, pointer, message)
    }

    fn source(&self, doc_id: DocId, pointer: &str) -> SourceRef {
        // Every parser node carries a `DocId` allocated by this immutable document graph.
        let document = self
            .graph
            .document(doc_id)
            .expect("parser node IDs originate from the document graph");
        let mut source = SourceRef::new(document.source_id.as_str(), pointer);
        if let Some(reverse) = document.origin.reverse() {
            source.origin_pointer = Some(reverse.origin(pointer).into());
        }
        source
    }

    fn source_id(&self, doc_id: DocId) -> &str {
        // Every parser node carries a `DocId` allocated by this immutable document graph.
        self.graph
            .document(doc_id)
            .expect("parser node IDs originate from the document graph")
            .source_id
            .as_str()
    }
}

/// Why a collected target names a schema, which decides whether it is guaranteed to resolve.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RefOrigin {
    /// A `$ref`. The loader resolved and validated every one of these before parsing began.
    Reference,
    /// A discriminator `mapping` value. The loader never sees these, so the target may name
    /// nothing at all — real documents ship mappings that point into thin air.
    DiscriminatorMapping,
}

/// Collects every `$ref` target reachable inside one schema tree.
pub(crate) fn collect_schema_refs(schema: &SchemaNode, out: &mut Vec<(SchemaRef, RefOrigin)>) {
    match schema {
        SchemaNode::Ref { target, .. } => out.push((target.clone(), RefOrigin::Reference)),
        SchemaNode::Object {
            properties,
            additional_properties,
            ..
        } => {
            for (_, property, _) in properties {
                collect_schema_refs(property, out);
            }
            match additional_properties {
                AdditionalProperties::Schema(schema) => collect_schema_refs(schema, out),
                AdditionalProperties::Allowed(inner) => {
                    // The parser never builds Allowed(Some(..)) — that shape only appears
                    // in post-parse merge results, after this collection pass has run.
                    debug_assert!(inner.is_none(), "parse-stage Allowed carries no schema");
                }
                AdditionalProperties::Forbidden => {}
            }
        }
        SchemaNode::Array { items, .. } => collect_schema_refs(items, out),
        SchemaNode::Tuple {
            prefix_items, rest, ..
        } => {
            for item in prefix_items {
                collect_schema_refs(item, out);
            }
            if let TupleRest::Schema(schema) = rest {
                collect_schema_refs(schema, out);
            }
        }
        SchemaNode::AllOf { branches, .. } => {
            for branch in branches {
                collect_schema_refs(branch, out);
            }
        }
        SchemaNode::AnyOf {
            branches,
            discriminator,
            ..
        }
        | SchemaNode::OneOf {
            branches,
            discriminator,
            ..
        } => {
            for branch in branches {
                collect_schema_refs(branch, out);
            }
            // A discriminator mapping names a component the branches need not `$ref` — it is a
            // reference in every sense that matters here, even though it is not spelled `$ref`.
            if let Some(discriminator) = discriminator {
                for target in discriminator
                    .mapping
                    .iter()
                    .map(|(_, target)| target)
                    .chain(&discriminator.default_mapping)
                    .filter_map(|target| target.schema.clone())
                {
                    out.push((target, RefOrigin::DiscriminatorMapping));
                }
            }
        }
        SchemaNode::Primitive { .. }
        | SchemaNode::Finite { .. }
        | SchemaNode::Any { .. }
        | SchemaNode::Never { .. }
        | SchemaNode::Unknown { .. } => {}
    }
    let applicators = schema.meta().validation_applicators();
    if let Some(schema) = &applicators.not {
        collect_schema_refs(schema, out);
    }
    if let Some(schema) = &applicators.property_names {
        collect_schema_refs(schema, out);
    }
    for pattern in &applicators.pattern_properties {
        collect_schema_refs(&pattern.schema, out);
    }
    if let Some(contains) = &applicators.contains {
        collect_schema_refs(&contains.schema, out);
    }
    for (_, schema) in &applicators.dependent_schemas {
        collect_schema_refs(schema, out);
    }
    if let Some(conditional) = &applicators.conditional {
        collect_schema_refs(&conditional.condition, out);
        if let Some(schema) = &conditional.then_schema {
            collect_schema_refs(schema, out);
        }
        if let Some(schema) = &conditional.else_schema {
            collect_schema_refs(schema, out);
        }
    }
    if let Some(schema) = &applicators.unevaluated_properties {
        collect_schema_refs(schema, out);
    }
    if let Some(schema) = &applicators.unevaluated_items {
        collect_schema_refs(schema, out);
    }
}

/// Collects the `$ref` targets of one media type: its schema, the event envelope of JSON-data server-sent events, and its Encoding Object header schemas.
fn collect_media_type_refs(media_type: &MediaType, out: &mut Vec<(SchemaRef, RefOrigin)>) {
    collect_schema_refs(&media_type.schema, out);
    if let Some(Sequence::EventStream(SseData::Json { envelope })) = &media_type.sequence {
        collect_schema_refs(envelope, out);
    }
    for encoding in media_type.encoding_objects() {
        for (_, header) in &encoding.headers {
            collect_schema_refs(&header.schema, out);
        }
    }
}

/// Collects the `$ref` targets of an operation's schemas, and of its callbacks' operations, so every schema they name is materialized and survives pruning: parameters, response headers, and request-body and response media types including their Encoding Object header schemas.
/// Emission renders and validates only the request-body encoding headers (`validate_model`, `prewarm_all_of`, `resolve_positions_used`); response encoding headers describe part headers the response decoder never surfaces, so their targets are collected only to keep them resolvable.
pub(crate) fn collect_operation_refs(operation: &Operation, out: &mut Vec<(SchemaRef, RefOrigin)>) {
    for schema in operation.parameter_schemas() {
        collect_schema_refs(schema, out);
    }
    if let Some(body) = &operation.request_body {
        for media_type in &body.media_types {
            collect_media_type_refs(media_type, out);
        }
    }
    for response in &operation.responses {
        for media_type in &response.media_types {
            collect_media_type_refs(media_type, out);
        }
        for (_, header) in &response.headers {
            collect_schema_refs(&header.schema, out);
        }
    }
    for callback in &operation.callbacks {
        for expression in &callback.expressions {
            for operation in &expression.operations {
                collect_operation_refs(operation, out);
            }
        }
    }
}

const SCHEMA_NAME_STRUCTURAL_SEGMENTS: [&str; 10] = [
    "schema",
    "items",
    "additionalProperties",
    "allOf",
    "anyOf",
    "oneOf",
    "prefixItems",
    "patternProperties",
    "contains",
    "dependentSchemas",
];

/// Names an external schema from its document stem or the named and structural context in its
/// defining pointer.
///
/// A document-root schema uses the referenced file's stem. For a non-root schema, container
/// segments and media types are omitted. Remaining segments are JSON-Pointer unescaped
/// (`~1` → `/`, `~0` → `~`), and structural roles have their first ASCII character uppercased
/// before the parts are joined with spaces.
fn external_schema_name(json_pointer: &str, document_stem: &str) -> String {
    if json_pointer.is_empty() {
        return document_stem.to_owned();
    }

    let segments = json_pointer
        .trim_prefix('/')
        .split('/')
        .map(|segment| segment.replace("~1", "/").replace("~0", "~"))
        .collect::<Vec<_>>();
    let mut parts = Vec::new();
    let mut index = 0;
    while index < segments.len() {
        let segment = &segments[index];
        if (index == 0 && segment == "components") || (index == 1 && segments[0] == "components") {
            index += 1;
            continue;
        }
        // `content` introduces a Media Type map, and a media range always carries a `/`
        // (`application/json`, `*/*`). Testing the child rather than the keyword keeps a property
        // literally named `content` from swallowing its own child and losing the name.
        if segment == "content"
            && segments
                .get(index + 1)
                .is_some_and(|media| media.contains('/'))
        {
            index += 2;
            continue;
        }
        // A container keyword names nothing itself — its child does. No schema sits at a bare
        // container, so a container word in final position is a property name, not a container.
        if index + 1 < segments.len()
            && matches!(
                segment.as_str(),
                "$defs" | "definitions" | "properties" | "schema"
            )
        {
            index += 1;
            continue;
        }
        parts.push(
            if SCHEMA_NAME_STRUCTURAL_SEGMENTS.contains(&segment.as_str()) {
                uppercase_first_ascii(segment)
            } else {
                segment.clone()
            },
        );
        index += 1;
    }
    parts.join(" ")
}

fn uppercase_first_ascii(value: &str) -> String {
    format!("{}{}", value[..1].to_ascii_uppercase(), &value[1..])
}

/// An input error at an already-parsed node, the way `Parser::input_diagnostic` reports one.
fn source_input_diagnostic(
    code: &'static str,
    source: &SourceRef,
    message: impl Into<String>,
) -> Diagnostic {
    Diagnostic::input(code, message)
        .with_source(&source.source_id)
        .with_json_pointer(&source.json_pointer)
}

fn merge_parameters(path_parameters: &[Param], operation_parameters: Vec<Param>) -> Vec<Param> {
    let overridden = operation_parameters
        .iter()
        .map(|parameter| (parameter.name.as_str(), parameter.location))
        .collect::<HashSet<_>>();
    let mut merged: Vec<Param> = path_parameters
        .iter()
        .filter(|parameter| !overridden.contains(&(parameter.name.as_str(), parameter.location)))
        .cloned()
        .collect();
    merged.extend(operation_parameters);
    merged
}

fn parse_path_template(path: &str) -> Vec<Segment> {
    if path == "/" {
        return Vec::new();
    }
    path.trim_prefix('/')
        .split('/')
        .map(|segment| {
            let mut parts = Vec::new();
            let mut rest = segment;
            while let Some(open) = rest.find('{') {
                if open > 0 {
                    parts.push(SegmentPart::Literal(rest[..open].to_owned()));
                }
                let after_open = &rest[open + 1..];
                let Some(close) = after_open.find('}') else {
                    parts.push(SegmentPart::Literal(rest[open..].to_owned()));
                    rest = "";
                    break;
                };
                let name = &after_open[..close];
                if !name.is_empty() {
                    parts.push(SegmentPart::Param(name.to_owned()));
                }
                rest = &after_open[close + 1..];
            }
            if !rest.is_empty() {
                parts.push(SegmentPart::Literal(rest.to_owned()));
            }
            Segment { parts }
        })
        .collect()
}

fn parse_response_status(value: &str) -> Option<ResponseStatus> {
    if value == "default" {
        return Some(ResponseStatus::Default);
    }
    let bytes = value.as_bytes();
    if bytes.len() == 3
        && matches!(bytes[0], b'1'..=b'5')
        && bytes[1..].iter().all(u8::is_ascii_digit)
    {
        return Some(ResponseStatus::Exact(value.to_owned()));
    }
    if bytes.len() == 3 && matches!(bytes[0], b'1'..=b'5') && bytes[1..].eq_ignore_ascii_case(b"XX")
    {
        // Canonicalized here rather than tolerated downstream: the string reaches emitted MSW
        // matchers and the client's response-match keys verbatim, so a `4xx` that survived parse
        // would ship as a status range no response ever carries.
        return Some(ResponseStatus::Range(value.to_ascii_uppercase()));
    }
    None
}

fn finite_constraints_admit(finite: &ParsedFinite, ty: PrimitiveType) -> bool {
    let enum_admits = finite.enum_values.as_deref().is_none_or(|values| {
        values
            .iter()
            .any(|value| value_matches_primitive(value, ty))
    });
    let const_admits = finite
        .const_value
        .as_ref()
        .is_none_or(|value| value_matches_primitive(value, ty));
    enum_admits && const_admits
}

fn declared_value_domain(object: &Map<String, Value>) -> Option<(Vec<DeclaredType>, String)> {
    match object.get("type")? {
        Value::String(name) => Some((vec![DeclaredType::from_name(name)?], name.clone())),
        Value::Array(values) => {
            let names = values
                .iter()
                .map(Value::as_str)
                .collect::<Option<Vec<_>>>()?;
            let domains = names
                .iter()
                .map(|name| DeclaredType::from_name(name))
                .collect::<Option<Vec<_>>>()?;
            Some((domains, names.join(" | ")))
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::Object(_) => None,
    }
}

fn value_in_declared_domain(value: &Value, domains: &[DeclaredType], nullable: bool) -> bool {
    if value.is_null() && nullable {
        return true;
    }
    domains.iter().any(|domain| match domain {
        DeclaredType::String => value.is_string(),
        DeclaredType::Number => value.is_number(),
        DeclaredType::Integer => value
            .as_number()
            .is_some_and(json_number_is_mathematical_integer),
        DeclaredType::Boolean => value.is_boolean(),
        DeclaredType::Null => value.is_null(),
        DeclaredType::Object => value.is_object(),
        DeclaredType::Array => value.is_array(),
    })
}

fn retain_enum_extensions(meta: &mut SchemaMeta, original_len: usize, indices: &[usize]) {
    let Some(mut extensions) = meta.enum_extensions.take() else {
        return;
    };
    for extension in [
        &mut extensions.enum_varnames,
        &mut extensions.enum_names,
        &mut extensions.enum_descriptions,
        &mut extensions.enum_descriptions_camel,
    ] {
        if let Some(Value::Array(values)) = extension
            && values.len() == original_len
        {
            *values = indices
                .iter()
                .filter_map(|index| values.get(*index).cloned())
                .collect();
        }
    }
    meta.enum_extensions = box_if_populated(*extensions);
}

fn value_matches_primitive(value: &Value, ty: PrimitiveType) -> bool {
    match ty {
        PrimitiveType::String => value.is_string(),
        PrimitiveType::Number => value.is_number(),
        PrimitiveType::Integer => value
            .as_number()
            .is_some_and(json_number_is_mathematical_integer),
        PrimitiveType::Boolean => value.is_boolean(),
        PrimitiveType::Null => value.is_null(),
    }
}

fn json_number_is_mathematical_integer(number: &serde_json::Number) -> bool {
    if number.is_i64() || number.is_u64() {
        return true;
    }
    let raw = number.to_string();
    let (mantissa, exponent) =
        raw.split_once(['e', 'E'])
            .map_or((raw.as_str(), 0_i64), |(mantissa, exponent)| {
                let exponent = exponent.parse::<i64>().unwrap_or_else(|_| {
                    if exponent.starts_with('-') {
                        i64::MIN
                    } else {
                        i64::MAX
                    }
                });
                (mantissa, exponent)
            });
    let fractional_digits = mantissa
        .split_once('.')
        .map_or(0, |(_, fraction)| fraction.trim_end_matches('0').len());
    exponent >= i64::try_from(fractional_digits).unwrap_or(i64::MAX)
}

fn collect_numeric_constraints(
    object: &Map<String, Value>,
    version: OasVersion,
) -> NumericConstraints {
    let exclusive = |key: &str| match version {
        OasVersion::V3_0 => object
            .get(key)
            .and_then(Value::as_bool)
            .map(ExclusiveBound::Boolean),
        OasVersion::V3_1 | OasVersion::V3_2 => object
            .get(key)
            .and_then(Value::as_number)
            .cloned()
            .map(ExclusiveBound::Number),
    };
    NumericConstraints {
        minimum: object.get("minimum").and_then(Value::as_number).cloned(),
        maximum: object.get("maximum").and_then(Value::as_number).cloned(),
        exclusive_minimum: exclusive("exclusiveMinimum"),
        exclusive_maximum: exclusive("exclusiveMaximum"),
        // JSON Schema requires multipleOf > 0 and codegen requires a finite binary64. Invalid
        // divisors are diagnosed as OASTS2204 in schema_meta; this filter keeps them out of the
        // validator kernel and constraint docs.
        multiple_of: object
            .get("multipleOf")
            .and_then(Value::as_number)
            .filter(|number| number.as_f64().is_some_and(|value| value > 0.0))
            .cloned(),
    }
}

fn collect_string_constraints(object: &Map<String, Value>) -> StringConstraints {
    StringConstraints {
        min_length: object.get("minLength").and_then(Value::as_u64),
        max_length: object.get("maxLength").and_then(Value::as_u64),
        pattern: string_field(object, "pattern"),
    }
}

fn collect_array_constraints(object: &Map<String, Value>) -> ArrayConstraints {
    ArrayConstraints {
        min_items: object.get("minItems").and_then(Value::as_u64),
        max_items: object.get("maxItems").and_then(Value::as_u64),
        unique_items: bool_field(object, "uniqueItems"),
    }
}

fn collect_object_constraints(object: &Map<String, Value>) -> ObjectConstraints {
    let mut seen_required = HashSet::new();
    ObjectConstraints {
        min_properties: object.get("minProperties").and_then(Value::as_u64),
        max_properties: object.get("maxProperties").and_then(Value::as_u64),
        required: object
            .get("required")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|name| seen_required.insert(*name))
            .map(str::to_owned)
            .collect(),
    }
}

fn collect_dependent_required(object: &Map<String, Value>) -> Vec<(String, Vec<String>)> {
    object
        .get("dependentRequired")
        .and_then(Value::as_object)
        .map(|dependencies| {
            dependencies
                .iter()
                .map(|(name, required)| {
                    let required = required
                        .as_array()
                        .map(|values| {
                            values
                                .iter()
                                .filter_map(Value::as_str)
                                .map(str::to_owned)
                                .collect()
                        })
                        .unwrap_or_default();
                    (name.clone(), required)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn pattern_property_type_key(pattern: &str) -> Option<PatternPropertyKey> {
    let anchored_start = pattern.starts_with('^');
    let without_start = pattern.trim_prefix('^');
    let anchored_end = without_start.ends_with('$') && !without_start.ends_with("\\$");
    // ECMAScript `$` also matches immediately before a final line terminator, so neither `foo$`
    // nor `^foo$` denotes a plain TypeScript suffix/exact key space. Keep those patterns on the
    // validators-only path instead of emitting an index signature that excludes valid matches.
    if pattern == "$" {
        return Some(PatternPropertyKey::All);
    }
    if anchored_end {
        return None;
    }
    let body = without_start;
    let mut literal = String::with_capacity(body.len());
    let mut chars = body.chars();
    while let Some(character) = chars.next() {
        if character == '\\' {
            let escaped = chars.next()?;
            if !matches!(
                escaped,
                '\\' | '.' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '^' | '$'
            ) {
                return None;
            }
            literal.push(escaped);
        } else if matches!(
            character,
            '.' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '^' | '$'
        ) {
            return None;
        } else {
            literal.push(character);
        }
    }
    match (anchored_start, literal.is_empty()) {
        (false, true) | (true, true) => Some(PatternPropertyKey::All),
        (true, false) => Some(PatternPropertyKey::Prefix(literal)),
        (false, false) => Some(PatternPropertyKey::Contains(literal)),
    }
}

fn collect_constraints(object: &Map<String, Value>, numeric: &NumericConstraints) -> Vec<String> {
    let mut constraints = Vec::new();
    for key in [
        "minLength",
        "maxLength",
        "pattern",
        "minimum",
        "maximum",
        "exclusiveMinimum",
        "exclusiveMaximum",
        "multipleOf",
        "minItems",
        "maxItems",
        "uniqueItems",
        "minProperties",
        "maxProperties",
    ] {
        let numeric_value = match key {
            "minimum" => numeric.minimum.as_ref().map(ToString::to_string),
            "maximum" => numeric.maximum.as_ref().map(ToString::to_string),
            "exclusiveMinimum" => numeric
                .exclusive_minimum
                .as_ref()
                .map(render_exclusive_bound),
            "exclusiveMaximum" => numeric
                .exclusive_maximum
                .as_ref()
                .map(render_exclusive_bound),
            _ => None,
        };
        let rendered = if key == "multipleOf" {
            numeric.multiple_of.as_ref().map(ToString::to_string)
        } else {
            numeric_value.or_else(|| object.get(key).map(compact_json))
        };
        if let Some(rendered) = rendered {
            constraints.push(format!("{key}: {rendered}"));
        }
    }
    if let Some(format) = object.get("format").and_then(Value::as_str) {
        let ty = object.get("type").and_then(Value::as_str).unwrap_or("");
        if !is_consumed_format(ty, format) {
            constraints.push(format!("format: {format}"));
        }
    }
    constraints
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SchemaMetaContent {
    None,
    Annotations,
    Complex,
}

/// Classifies metadata in one key walk. Annotation-only schemas can skip every constraint and
/// applicator collector, while structurally-only schemas retain the existing empty-meta reject.
///
/// `const`, `prefixItems` and `dependentRequired` are structural under 3.1, where the dispatch
/// consumes them. Under 3.0 the dispatch cannot, so they are meta the validators artifact has to
/// see — classifying them as annotations would leave the reject list empty and let a check ship
/// that silently ignores them.
fn schema_meta_content(object: &Map<String, Value>, version: OasVersion) -> SchemaMetaContent {
    let mut content = SchemaMetaContent::None;
    for key in object.keys() {
        if version == OasVersion::V3_0
            && matches!(key.as_str(), "const" | "prefixItems" | "dependentRequired")
        {
            return SchemaMetaContent::Complex;
        }
        match key.as_str() {
            "minimum"
            | "maximum"
            | "exclusiveMinimum"
            | "exclusiveMaximum"
            | "multipleOf"
            | "minLength"
            | "maxLength"
            | "pattern"
            | "minItems"
            | "maxItems"
            | "uniqueItems"
            | "minProperties"
            | "maxProperties"
            | "required"
            | "format"
            | "$dynamicRef"
            | "$recursiveRef"
            | "propertyNames"
            | "patternProperties"
            | "contains"
            | "minContains"
            | "maxContains"
            | "dependentSchemas"
            | "if"
            | "then"
            | "else"
            | "unevaluatedProperties"
            | "unevaluatedItems"
            | "additionalItems"
            | "not" => return SchemaMetaContent::Complex,
            "example"
            | "examples"
            | "nullable"
            | "additionalProperties"
            | "items"
            | "readOnly"
            | "writeOnly"
            | "contentEncoding"
            | "title"
            | "description"
            | "deprecated"
            | "default"
            | "$comment"
            | "x-enum-varnames"
            | "x-enumNames"
            | "x-enum-descriptions"
            | "x-enumDescriptions" => content = SchemaMetaContent::Annotations,
            _ => {}
        }
    }
    content
}

/// True when a schema object carries any typed or value-constraint keyword — the "typed piece" a
/// conjunction lowering must preserve as a real branch. Pure annotations (title, description,
/// default, example(s), deprecated, readOnly, writeOnly, nullable, `x-*`) are not pieces. The
/// version gate mirrors the dispatch: `prefixItems`, `const`, `dependentRequired`, and
/// `contentEncoding` are OpenAPI 3.1 only, so in 3.0 they do not count. A 3.0 object carrying one
/// of them does reach here — that is exactly the sibling question this answers — and the keyword
/// must not be the sibling that keeps the node alive, because 3.0 has no lowering for it.
fn has_typed_or_constraint_content(object: &Map<String, Value>, version: OasVersion) -> bool {
    const BOTH_VERSIONS: [&str; 20] = [
        "type",
        "properties",
        "required",
        "additionalProperties",
        "items",
        "enum",
        "minimum",
        "maximum",
        "exclusiveMinimum",
        "exclusiveMaximum",
        "multipleOf",
        "minLength",
        "maxLength",
        "pattern",
        "minItems",
        "maxItems",
        "uniqueItems",
        "minProperties",
        "maxProperties",
        "format",
    ];
    const V3_1_ONLY: [&str; 4] = [
        "prefixItems",
        "const",
        "dependentRequired",
        "contentEncoding",
    ];
    BOTH_VERSIONS.iter().any(|key| object.contains_key(*key))
        || (version >= OasVersion::V3_1 && V3_1_ONLY.iter().any(|key| object.contains_key(*key)))
}

/// Whether the lowered node carries a `not` that admits every instance, and so admits nothing
/// itself.
///
/// Two places have to be looked at, because a schema object carrying more than one independent
/// piece is lowered to a conjunction and `split_for_conjunction` hands the `not` to the **typed**
/// branch rather than the wrapper. Reading only the wrapper silently stopped lowering exactly the
/// shapes that carry a sibling — `{$ref: …, minProperties: 1, not: {}}` rendered as its reference
/// while the validator beside it rejected every value, which is the divergence this rule exists to
/// close. One conjunct admitting nothing is enough: a conjunction is satisfied only by a value that
/// satisfies all of it.
fn node_negates_everything(node: &SchemaNode) -> bool {
    fn negates(node: &SchemaNode) -> bool {
        node.meta()
            .validation_applicators()
            .not
            .as_deref()
            .is_some_and(schema_admits_everything)
    }
    if negates(node) {
        return true;
    }
    match node {
        SchemaNode::AllOf { branches, .. } => branches.iter().any(negates),
        _ => false,
    }
}

/// Whether the lowered schema accepts every JSON instance. Typeless constraint groups and
/// validation applicators still narrow an `Any` node, while annotations and content encoding do
/// not. Rejected validation keywords keep the classification conservative because their semantics
/// are unavailable in the lowered IR.
fn schema_admits_everything(schema: &SchemaNode) -> bool {
    matches!(
        schema,
        SchemaNode::Any { meta }
            if meta.numeric_constraints.is_none()
                && meta.string_constraints.is_none()
                && meta.array_constraints.is_none()
                && meta.object_constraints.is_none()
                && meta.validation_applicators.is_none()
                && meta.rejected_validation_keywords.is_empty()
    )
}

/// Source-only meta for a synthetic conjunction branch (`$ref`/`oneOf`/`anyOf` piece). Docs,
/// nullability, and constraints live on the wrapper or the typed branch, never on these pieces.
fn minimal_conjunction_meta(source: &SourceRef) -> SchemaMeta {
    SchemaMeta {
        source: source.clone(),
        ..SchemaMeta::default()
    }
}

fn render_exclusive_bound(bound: &ExclusiveBound) -> String {
    match bound {
        ExclusiveBound::Boolean(value) => value.to_string(),
        ExclusiveBound::Number(value) => value.to_string(),
    }
}

/// Whether `uri` names a dialect the compiler reads as its own: an OpenAPI 3.1 or 3.2 dialect, or plain JSON Schema 2020-12.
fn is_recognized_dialect(uri: &str) -> bool {
    const OPENAPI_DIALECTS: [&str; 2] = [
        "https://spec.openapis.org/oas/3.1/dialect/",
        "https://spec.openapis.org/oas/3.2/dialect/",
    ];
    const JSON_SCHEMA_2020_12: &str = "https://json-schema.org/draft/2020-12/schema";
    OPENAPI_DIALECTS.iter().any(|prefix| {
        uri.strip_prefix(prefix)
            .is_some_and(|name| !name.is_empty() && !name.contains(['/', '?', '#']))
    }) || uri.strip_suffix('#').unwrap_or(uri) == JSON_SCHEMA_2020_12
}

fn is_consumed_format(ty: &str, format: &str) -> bool {
    match ty {
        "string" => matches!(
            format,
            "byte"
                | "binary"
                | "date"
                | "date-time"
                | "time"
                | "password"
                | "uuid"
                | "uri"
                | "email"
                | "hostname"
                | "ipv4"
                | "ipv6"
                | "uri-reference"
                | "duration"
        ),
        "number" => matches!(format, "float" | "double"),
        "integer" => matches!(format, "int32" | "int64"),
        _ => false,
    }
}

fn compact_json(value: &Value) -> String {
    // `serde_json::Value` has no map keys or values that its serializer can reject.
    serde_json::to_string(value).expect("serializing a JSON value cannot fail")
}

/// Whether a component name or a security requirement key reads as a URI reference rather than a plain name: it carries a scheme or path delimiter, or starts a fragment or a dot segment.
pub(crate) fn looks_like_uri_reference(name: &str) -> bool {
    name.contains([':', '/']) || name.starts_with(['#', '.'])
}

fn string_field(object: &Map<String, Value>, key: &str) -> Option<String> {
    object.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn bool_field(object: &Map<String, Value>, key: &str) -> bool {
    object.get(key).and_then(Value::as_bool).unwrap_or(false)
}

/// Reads an array-of-strings field, skipping a non-array value and non-string entries.
fn string_array_field(object: &Map<String, Value>, key: &str) -> Vec<String> {
    object
        .get(key)
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
}

#[cfg(test)]
mod security_tests;

#[cfg(test)]
mod tests {
    use crate::inputs::InputRecorder;
    use std::path::{Path, PathBuf};

    use serde_json::json;
    use tempfile::TempDir;

    use super::*;
    use crate::config::{ResolvedConfig, load_single, load_single_from_json};
    use crate::ir::{ParamStyle, SecKind};
    use crate::loader::load_graph;
    use crate::pipeline::compile as compile_pipeline;
    use crate::semantic::{TargetCase, normalize_identifier};
    use crate::source::FetcherHandle;

    #[test]
    fn schema_meta_fast_reject_distinguishes_structural_and_metadata_keys() {
        let mut object = Map::new();
        object.insert("type".to_owned(), Value::String("string".to_owned()));
        object.insert("properties".to_owned(), Value::Object(Map::new()));
        object.insert(
            "$ref".to_owned(),
            Value::String("#/components/schemas/X".to_owned()),
        );
        assert_eq!(
            schema_meta_content(&object, OasVersion::V3_1),
            SchemaMetaContent::None
        );

        for key in [
            "example",
            "examples",
            "nullable",
            "additionalProperties",
            "items",
            "readOnly",
            "writeOnly",
            "contentEncoding",
            "title",
            "description",
            "deprecated",
            "default",
            "$comment",
            "x-enum-varnames",
            "x-enumNames",
            "x-enum-descriptions",
            "x-enumDescriptions",
        ] {
            let mut object = Map::new();
            object.insert(key.to_owned(), Value::Null);
            assert_eq!(
                schema_meta_content(&object, OasVersion::V3_1),
                SchemaMetaContent::Annotations,
                "{key}"
            );
        }
        for key in [
            "minimum",
            "maximum",
            "exclusiveMinimum",
            "exclusiveMaximum",
            "multipleOf",
            "minLength",
            "maxLength",
            "pattern",
            "minItems",
            "maxItems",
            "uniqueItems",
            "minProperties",
            "maxProperties",
            "required",
            "format",
            "$dynamicRef",
            "$recursiveRef",
            "propertyNames",
            "patternProperties",
            "contains",
            "minContains",
            "maxContains",
            "dependentSchemas",
            "if",
            "then",
            "else",
            "unevaluatedProperties",
            "unevaluatedItems",
            "additionalItems",
            "not",
        ] {
            let mut object = Map::new();
            object.insert(key.to_owned(), Value::Null);
            assert_eq!(
                schema_meta_content(&object, OasVersion::V3_1),
                SchemaMetaContent::Complex,
                "{key}"
            );
        }
        // The three keywords 3.1 consumes structurally and 3.0 can only reject.
        for key in ["const", "prefixItems", "dependentRequired"] {
            let mut object = Map::new();
            object.insert(key.to_owned(), Value::Null);
            assert_eq!(
                schema_meta_content(&object, OasVersion::V3_1),
                SchemaMetaContent::None,
                "{key}"
            );
            assert_eq!(
                schema_meta_content(&object, OasVersion::V3_0),
                SchemaMetaContent::Complex,
                "{key}"
            );
        }
    }
    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures")
            .join(name)
    }

    #[test]
    fn external_schema_name_derives_from_pointer_context() {
        let cases = [
            ("/$defs/JsonValue", "JsonValue"),
            ("/$defs/foo~1bar", "foo/bar"),
            (
                "/components/parameters/audit_method_type/schema",
                "audit_method_type Schema",
            ),
            (
                "/components/responses/Conflict/content/application~1json/schema",
                "Conflict Schema",
            ),
            (
                "/components/responses/R/content/application~1json/schema/oneOf/0",
                "R OneOf 0",
            ),
            (
                "/components/requestBodies/B/content/application~1json/schema",
                "B Schema",
            ),
            ("/components/schemas/Foo/properties/bar", "Foo bar"),
            ("/components/schemas/Foo/items", "Foo Items"),
            // A property whose name happens to be a container keyword still names its schema.
            ("/components/schemas/Foo/properties/content", "Foo content"),
            (
                "/components/schemas/Foo/properties/properties",
                "Foo properties",
            ),
        ];

        for (pointer, expected) in cases {
            assert_eq!(
                external_schema_name(pointer, "unused"),
                expected,
                "{pointer}"
            );
        }
        assert_eq!(external_schema_name("", "my-schema.v2"), "my-schema.v2");
    }

    #[test]
    fn an_inline_schema_under_a_declared_component_is_materialized() {
        // `/components/schemas/Envelope/properties/payload` shares the declared component's prefix,
        // so a prefix-only skip would leave it unnamed and every reference to it dangling.
        let document = schemas_doc(
            "3.1.0",
            json!({
                "Envelope": {
                    "type": "object",
                    "properties": { "payload": { "type": "object" } }
                },
                "Holder": {
                    "type": "object",
                    "properties": {
                        "inner": { "$ref": "#/components/schemas/Envelope/properties/payload" }
                    }
                }
            }),
        );
        let (_temp, ir, sink) = parse_value(&document);

        assert!(!sink.has_errors());
        let names = ir
            .schemas
            .iter()
            .map(|schema| schema.name.as_str())
            .collect::<Vec<_>>();
        // Materialized schemas are appended after the declared components, in pointer order.
        assert_eq!(names, ["Envelope", "Holder", "Envelope payload"]);
    }

    #[test]
    fn external_schema_name_normalizes_to_the_final_identifier() {
        for (pointer, expected) in [
            (
                "/components/parameters/audit_method_type/schema",
                "AuditMethodTypeSchema",
            ),
            (
                "/components/responses/R/content/application~1json/schema/oneOf/0",
                "ROneOf0",
            ),
        ] {
            assert_eq!(
                normalize_identifier(&external_schema_name(pointer, "unused"), TargetCase::Pascal),
                Ok(expected.to_owned())
            );
        }
    }

    fn chain_test_graph() -> (TempDir, DocumentGraph) {
        graph_for(&json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {}
        }))
    }

    fn chain_node<'graph>(graph: &'graph DocumentGraph, pointer: &str) -> NodeView<'graph> {
        let entry = graph.entry();
        NodeView {
            doc_id: entry.id,
            pointer: pointer.to_owned(),
            value: &entry.value,
        }
    }

    #[test]
    fn follow_ref_chain_reports_cycles() {
        let (_temp, graph) = chain_test_graph();
        let mut step = 0_u64;
        let error = follow_ref_chain(chain_node(&graph, "/start"), 10, &mut |_| {
            let pointer = format!("/parameters/{}", step % 2);
            step += 1;
            RefChainStep::Next {
                member: RefChainMember {
                    doc_index: 0,
                    pointer: pointer.clone(),
                },
                node: chain_node(&graph, &pointer),
            }
        })
        .expect_err("alternating targets form a cycle");

        assert_eq!(
            error,
            RefChainError::Cycle(vec![
                "/parameters/0".to_owned(),
                "/parameters/1".to_owned(),
                "/parameters/0".to_owned(),
            ])
        );
    }

    #[test]
    fn follow_ref_chain_reports_budget_exhaustion() {
        let (_temp, graph) = chain_test_graph();
        let mut step = 0_u64;
        let error = follow_ref_chain(chain_node(&graph, "/start"), 2, &mut |_| {
            let pointer = format!("/parameters/{step}");
            step += 1;
            RefChainStep::Next {
                member: RefChainMember {
                    doc_index: 0,
                    pointer: pointer.clone(),
                },
                node: chain_node(&graph, &pointer),
            }
        })
        .expect_err("three hops exceed a two-hop budget");

        assert_eq!(
            error,
            RefChainError::Budget(vec![
                "/parameters/0".to_owned(),
                "/parameters/1".to_owned(),
                "/parameters/2".to_owned(),
            ])
        );
    }

    #[test]
    fn follow_ref_chain_propagates_resolution_failures() {
        let (_temp, graph) = chain_test_graph();
        let diagnostic = Diagnostic::input(CODE_SHAPE, "boom".to_owned());
        let error = follow_ref_chain(chain_node(&graph, "/start"), 2, &mut |_| {
            RefChainStep::Fail(Box::new(diagnostic.clone()))
        })
        .expect_err("a failing hop aborts the chain");

        assert_eq!(error, RefChainError::Resolution(Box::new(diagnostic)));
    }

    #[test]
    fn ref_chain_failure_diagnostics_name_the_chain() {
        let resolution = Diagnostic::input(CODE_SHAPE, "inner".to_owned());
        assert_eq!(
            ref_chain_failure_diagnostic(
                "parameter",
                4,
                "entry",
                "/p",
                RefChainError::Resolution(Box::new(resolution.clone())),
            ),
            resolution
        );

        let cycle = ref_chain_failure_diagnostic(
            "parameter",
            4,
            "entry",
            "/p",
            RefChainError::Cycle(vec!["/a".to_owned(), "/b".to_owned()]),
        );
        assert_eq!(cycle.code, CODE_REF_CYCLE);
        assert_eq!(
            cycle.message,
            "parameter reference chain contains a cycle: /a -> /b"
        );
        assert_eq!(cycle.source_id.as_deref(), Some("entry"));
        assert_eq!(cycle.json_pointer.as_deref(), Some("/p"));

        let budget = ref_chain_failure_diagnostic(
            "parameter",
            4,
            "entry",
            "/p",
            RefChainError::Budget(vec!["/a".to_owned(), "/b".to_owned()]),
        );
        assert_eq!(budget.code, CODE_REF_DEPTH);
        assert_eq!(
            budget.message,
            "parameter reference chain exceeds maxRefDepth 4: /a -> /b"
        );
        assert_eq!(budget.source_id.as_deref(), Some("entry"));
        assert_eq!(budget.json_pointer.as_deref(), Some("/p"));
    }

    #[test]
    fn parameter_ref_chain_mid_resolution_failure_reports_the_hop_diagnostic() {
        let temp = TempDir::new().expect("temp directory");
        let config = json!({
            "schemaVersion": 1,
            "input": { "path": "openapi.json" },
            "output": "generated"
        });
        std::fs::write(
            temp.path().join("oasts.json"),
            serde_json::to_vec(&config).expect("config"),
        )
        .expect("write config");
        std::fs::write(
            temp.path().join("openapi.json"),
            br#"{"openapi":"3.1.0","info":{"title":"t","version":"1"},"paths":{"/pets":{"get":{"parameters":[{"$ref":"middle.json#/Hop"}],"responses":{"204":{"description":"ok"}}}}}}"#,
        )
        .expect("write entry");
        std::fs::write(
            temp.path().join("middle.json"),
            br#"{"Hop":{"$ref":"last.json#/Concrete"}}"#,
        )
        .expect("write middle");
        std::fs::write(
            temp.path().join("last.json"),
            br#"{"Concrete":{"name":"limit","in":"query","schema":{"type":"integer"}}}"#,
        )
        .expect("write last");
        let resolved = load_single(Some(Path::new("oasts.json")), temp.path()).expect("config");
        let mut load_sink = DiagnosticSink::new();
        let graph =
            load_graph(&resolved, &mut InputRecorder::off(), &mut load_sink).expect("graph");
        assert!(!load_sink.has_errors(), "{:#?}", load_sink.as_slice());
        std::fs::remove_file(temp.path().join("last.json")).expect("remove last hop");

        let mut sink = DiagnosticSink::new();
        let ir = parse(&graph, &mut sink).expect("supported OpenAPI version");

        assert!(sink.has_errors(), "{:#?}", sink.as_slice());
        assert!(ir.operations[0].parameters.is_empty());
    }

    #[test]
    fn parallel_parse_preserves_ir_and_diagnostic_order() {
        let mut schemas = Map::new();
        let mut paths = Map::new();
        for index in 0..80 {
            schemas.insert(
                format!("Schema{index:02}"),
                if index == 0 {
                    json!({ "$ref": "#/x-shared" })
                } else {
                    json!({
                        "type": "object",
                        "properties": {},
                        "required": ["missing"]
                    })
                },
            );
            paths.insert(
                format!("/path-{index:02}"),
                json!({
                    "get": {
                        "parameters": "invalid",
                        "responses": { "204": { "description": "ok" } }
                    }
                }),
            );
            // A second family of paths whose template parameters and declared parameters
            // disagree in both directions, so each one emits several OASTS2202 diagnostics
            // out of a HashSet difference. Ordering those by hasher iteration would make the
            // sequence inside one path depend on the hasher's per-instance seed.
            paths.insert(
                format!("/mismatch-{index:02}/{{alpha}}/{{bravo}}/{{charlie}}/{{delta}}"),
                json!({
                    "get": {
                        "parameters": [
                            { "name": "echo", "in": "path", "required": true,
                              "schema": { "type": "string" } },
                            { "name": "foxtrot", "in": "path", "required": true,
                              "schema": { "type": "string" } },
                            { "name": "golf", "in": "path", "required": true,
                              "schema": { "type": "string" } }
                        ],
                        "responses": { "204": { "description": "ok" } }
                    }
                }),
            );
        }
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "parallel parse", "version": "1" },
            "paths": paths,
            "components": { "schemas": schemas },
            "x-shared": { "type": "string" }
        });
        let (_temp, graph) = graph_for(&document);
        let mut expected_sink = DiagnosticSink::new();
        let expected = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .expect("serial pool")
            .install(|| parse(&graph, &mut expected_sink).expect("serial parse"));

        for thread_count in [2, 18] {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(thread_count)
                .build()
                .expect("parallel pool");
            for _ in 0..4 {
                let mut sink = DiagnosticSink::new();
                let actual = pool.install(|| parse(&graph, &mut sink).expect("parallel parse"));
                assert_eq!(actual, expected, "thread count {thread_count}");
                assert_eq!(sink, expected_sink, "thread count {thread_count}");
            }
        }
    }

    #[test]
    fn single_document_materialization_fast_reject_depends_on_entry_defs_references() {
        assert!(!should_materialize_external_schemas(1, false));
        assert!(should_materialize_external_schemas(1, true));
    }

    fn load_fixture(name: &str) -> (ResolvedConfig, DocumentGraph) {
        let directory = fixture(name);
        let config_path = directory.join("oasts.yaml");
        let config = load_single(Some(&config_path), &directory).expect("fixture config");
        let mut sink = DiagnosticSink::new();
        let graph =
            load_graph(&config, &mut InputRecorder::off(), &mut sink).expect("fixture graph");
        assert!(!sink.has_errors(), "{:?}", sink.as_slice());
        (config, graph)
    }

    fn graph_for(document: &Value) -> (TempDir, DocumentGraph) {
        let temp = TempDir::new().expect("temp directory");
        let config = json!({
            "schemaVersion": 1,
            "input": { "path": "openapi.json" },
            "output": "generated"
        });
        std::fs::write(
            temp.path().join("oasts.json"),
            serde_json::to_vec(&config).expect("config json"),
        )
        .expect("write config");
        std::fs::write(
            temp.path().join("openapi.json"),
            serde_json::to_vec(document).expect("document json"),
        )
        .expect("write document");
        let resolved =
            load_single(Some(Path::new("oasts.json")), temp.path()).expect("resolved config");
        let mut sink = DiagnosticSink::new();
        let graph = load_graph(&resolved, &mut InputRecorder::off(), &mut sink).expect("graph");
        assert!(!sink.has_errors());
        (temp, graph)
    }

    fn parse_value(document: &Value) -> (TempDir, Ir, DiagnosticSink) {
        let (temp, graph) = graph_for(document);
        let mut sink = DiagnosticSink::new();
        let ir = parse(&graph, &mut sink).expect("supported OpenAPI version");
        (temp, ir, sink)
    }

    fn compile_value(
        document: &Value,
    ) -> (
        TempDir,
        Option<Vec<crate::emit::GeneratedFile>>,
        DiagnosticSink,
    ) {
        let temp = TempDir::new().expect("temp directory");
        let config = json!({
            "schemaVersion": 1,
            "input": { "path": "openapi.json" },
            "output": "generated"
        });
        std::fs::write(
            temp.path().join("oasts.json"),
            serde_json::to_vec(&config).expect("config json"),
        )
        .expect("write config");
        std::fs::write(
            temp.path().join("openapi.json"),
            serde_json::to_vec(document).expect("document json"),
        )
        .expect("write document");
        let resolved =
            load_single(Some(Path::new("oasts.json")), temp.path()).expect("resolved config");
        let mut sink = DiagnosticSink::new();
        let files = compile_pipeline(
            &resolved,
            FetcherHandle::None,
            true,
            &mut InputRecorder::off(),
            &mut sink,
        );
        (temp, files, sink)
    }

    #[test]
    fn declared_value_domain_helpers_cover_every_json_type() {
        for (name, expected) in [
            ("string", DeclaredType::String),
            ("number", DeclaredType::Number),
            ("integer", DeclaredType::Integer),
            ("boolean", DeclaredType::Boolean),
            ("null", DeclaredType::Null),
            ("object", DeclaredType::Object),
            ("array", DeclaredType::Array),
        ] {
            assert_eq!(DeclaredType::from_name(name), Some(expected));
        }
        assert_eq!(DeclaredType::from_name("unknown"), None);

        for (value, domain) in [
            (json!("value"), DeclaredType::String),
            (json!(1.5), DeclaredType::Number),
            (json!(1.0), DeclaredType::Integer),
            (json!(true), DeclaredType::Boolean),
            (Value::Null, DeclaredType::Null),
            (json!({}), DeclaredType::Object),
            (json!([]), DeclaredType::Array),
        ] {
            assert!(value_in_declared_domain(&value, &[domain], false));
        }
        assert!(!value_in_declared_domain(
            &json!(1.5),
            &[DeclaredType::Integer],
            false
        ));
        assert!(value_in_declared_domain(
            &Value::Null,
            &[DeclaredType::String],
            true
        ));

        let scalar = json!({ "type": "string" });
        assert_eq!(
            declared_value_domain(scalar.as_object().expect("object")),
            Some((vec![DeclaredType::String], "string".to_owned()))
        );
        let union = json!({ "type": ["array", "null"] });
        assert_eq!(
            declared_value_domain(union.as_object().expect("object")),
            Some((
                vec![DeclaredType::Array, DeclaredType::Null],
                "array | null".to_owned()
            ))
        );
        for unrecognized in [
            json!({}),
            json!({ "type": "unknown" }),
            json!({ "type": [1] }),
            json!({ "type": ["string", "unknown"] }),
            json!({ "type": true }),
        ] {
            assert_eq!(
                declared_value_domain(unrecognized.as_object().expect("object")),
                None
            );
        }
    }

    #[test]
    fn enum_extension_filtering_tracks_retained_member_indices() {
        let mut meta = SchemaMeta::default();
        retain_enum_extensions(&mut meta, 2, &[1]);
        assert!(meta.enum_extensions.is_none());

        meta.enum_extensions = box_if_populated(EnumExtensionData {
            enum_varnames: Some(json!(["First", "Second"])),
            enum_names: Some(json!(["First", "Second"])),
            enum_descriptions: Some(json!(["first", "second"])),
            enum_descriptions_camel: Some(json!(["first", "second"])),
        });
        retain_enum_extensions(&mut meta, 2, &[1]);
        let extensions = meta.enum_extensions();
        assert_eq!(extensions.enum_varnames, Some(json!(["Second"])));
        assert_eq!(extensions.enum_names, Some(json!(["Second"])));
        assert_eq!(extensions.enum_descriptions, Some(json!(["second"])));
        assert_eq!(extensions.enum_descriptions_camel, Some(json!(["second"])));

        meta.enum_extensions = box_if_populated(EnumExtensionData {
            enum_varnames: Some(json!("not an array")),
            enum_names: Some(json!(["wrong length"])),
            ..EnumExtensionData::default()
        });
        retain_enum_extensions(&mut meta, 2, &[0]);
        let extensions = meta.enum_extensions();
        assert_eq!(extensions.enum_varnames, Some(json!("not an array")));
        assert_eq!(extensions.enum_names, Some(json!(["wrong length"])));
    }

    #[test]
    fn tuple_finite_values_use_the_same_domain_filter() {
        let document = schemas_doc(
            "3.1.0",
            json!({
                "Tuple": {
                    "type": "array",
                    "prefixItems": [{ "type": "string" }],
                    "enum": [["value"], false]
                },
                "EmptyAndImpossible": {
                    "type": "string",
                    "enum": [],
                    "const": false
                }
            }),
        );
        let (_temp, ir, sink) = parse_value(&document);
        assert!(sink.as_slice().iter().any(|diagnostic| {
            diagnostic.code == CODE_ENUM_RULE_14
                && diagnostic.severity == Severity::Warning
                && diagnostic.message.contains("enum member false")
        }));
        assert!(sink.as_slice().iter().any(|diagnostic| {
            diagnostic.code == CODE_ENUM_RULE_14
                && diagnostic.severity == Severity::Warning
                && diagnostic.message.contains("OpenAPI 3.1 or later (SHOULD)")
        }));
        assert!(matches!(ir.schemas[0].schema, SchemaNode::Tuple { .. }));
        assert!(matches!(ir.schemas[1].schema, SchemaNode::Never { .. }));
    }

    #[test]
    fn finite_type_array_and_tuple_paths_lower_to_never() {
        let document = schemas_doc(
            "3.1.0",
            json!({
                "UnknownUnion": {
                    "type": ["string", "unknown"],
                    "enum": ["value"]
                },
                "ImpossibleUnion": {
                    "type": ["string", "null"],
                    "enum": [false]
                },
                "TrackedConst": {
                    "type": "string",
                    "enum": ["value"],
                    "const": false,
                    "x-enum-varnames": ["Value"]
                },
                "UnknownTupleDomain": {
                    "type": "unknown",
                    "prefixItems": [{ "type": "string" }],
                    "enum": [["value"]]
                },
                "NullableTuple": {
                    "type": ["array", "null"],
                    "prefixItems": [{ "type": "string" }],
                    "enum": [null]
                },
                "ImpossibleTuple": {
                    "type": "array",
                    "prefixItems": [{ "type": "string" }],
                    "enum": [false]
                }
            }),
        );
        let (_temp, ir, sink) = parse_value(&document);
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        assert!(matches!(ir.schemas[0].schema, SchemaNode::AnyOf { .. }));
        assert!(matches!(ir.schemas[1].schema, SchemaNode::Never { .. }));
        assert!(matches!(ir.schemas[2].schema, SchemaNode::Never { .. }));
        assert!(matches!(ir.schemas[3].schema, SchemaNode::Tuple { .. }));
        assert!(matches!(ir.schemas[4].schema, SchemaNode::Tuple { .. }));
        assert!(matches!(ir.schemas[5].schema, SchemaNode::Never { .. }));
    }

    #[test]
    fn a_conjunction_without_a_typed_half_keeps_its_narrowing_applicators() {
        let document = schemas_doc(
            "3.1.0",
            json!({
                "Named": { "type": "object", "properties": { "name": { "type": "string" } } },
                "PropertyNames": {
                    "propertyNames": { "pattern": "^x-" },
                    "allOf": [{ "$ref": "#/components/schemas/Named" }],
                    "oneOf": [{ "type": "object" }, { "type": "object" }]
                },
                "NegatesEverything": {
                    "not": {},
                    "allOf": [{ "$ref": "#/components/schemas/Named" }],
                    "oneOf": [{ "type": "object" }, { "type": "object" }]
                },
                "BesideUnevaluated": {
                    "propertyNames": { "pattern": "^x-" },
                    "unevaluatedProperties": false,
                    "allOf": [{ "$ref": "#/components/schemas/Named" }],
                    "oneOf": [{ "type": "object" }, { "type": "object" }]
                }
            }),
        );
        let (_temp, ir, sink) = parse_value(&document);
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        // Two applicators and no typed content emit no typed branch, so the narrowing applicators
        // the split parks there have to travel on the wrapper or leave the tree with it. Losing
        // `propertyNames` drops the very check its diagnostic says the validators emit instead.
        assert!(
            schema_named(&ir, "PropertyNames")
                .meta()
                .validation_applicators()
                .property_names
                .is_some()
        );
        // A `not` admitting every instance admits none, which the caller can only lower if the
        // `not` is still on the node it reads.
        assert!(matches!(
            schema_named(&ir, "NegatesEverything"),
            SchemaNode::Never { .. }
        ));
        // The wrapper already holds the `unevaluated*` half of the split, and the narrowing
        // applicators join it rather than replacing it.
        let beside_unevaluated = schema_named(&ir, "BesideUnevaluated")
            .meta()
            .validation_applicators();
        assert!(beside_unevaluated.property_names.is_some());
        assert!(matches!(
            beside_unevaluated.unevaluated_properties.as_deref(),
            Some(SchemaNode::Never { .. })
        ));
    }

    #[test]
    fn dialect_unsupported_keywords_keep_their_representable_siblings() {
        let document = schemas_doc(
            "3.0.3",
            json!({
                "ConstWithType": { "type": "string", "const": "unavailable" },
                "BareConst": { "const": "unavailable" },
                "PropertyNamesWithProperties": {
                    "type": "object",
                    "properties": { "a": { "type": "string" } },
                    "propertyNames": { "type": "string" }
                },
                "PrefixItemsWithItems": {
                    "type": "array",
                    "items": { "type": "string" },
                    "prefixItems": [{ "type": "string" }]
                },
                "DependentRequiredWithProperties": {
                    "type": "object",
                    "properties": { "a": { "type": "string" }, "b": { "type": "string" } },
                    "dependentRequired": { "a": ["b"] }
                },
                "ConstWithApplicatorOnly": {
                    "const": "x",
                    "oneOf": [{ "type": "string" }, { "type": "integer" }]
                },
                "ConstOnATypeArray": {
                    "type": ["string", "null"],
                    "const": "x",
                    "minLength": 3
                },
                "TwoKeywordsOnOneNode": {
                    "type": "array",
                    "items": { "type": "string" },
                    "contains": { "type": "string" },
                    "minContains": 1
                },
                "ConstOnAnObject": {
                    "type": "object",
                    "properties": { "a": { "type": "string" } },
                    "const": { "a": "x" }
                },
                "PatternPropertiesBesideAdditionalProperties": {
                    "type": "object",
                    "additionalProperties": false,
                    "patternProperties": { "^x-": { "type": "string" } }
                },
                "PrefixItemsBesideItems": {
                    "type": "array",
                    "items": { "type": "string" },
                    "prefixItems": [{ "type": "integer" }]
                },
                "TwoApplicatorsAndNoTypedHalf": {
                    "const": "x",
                    "allOf": [{ "type": "object" }],
                    "oneOf": [{ "type": "string" }, { "type": "integer" }]
                }
            }),
        );
        let (_temp, ir, sink) = parse_value(&document);

        // The sibling `type` survives, and `const` is not reinterpreted as a literal: 3.0 has no
        // `const`, so the value is dropped rather than narrowed onto the type.
        assert!(matches!(
            schema_named(&ir, "ConstWithType"),
            SchemaNode::Primitive {
                ty: PrimitiveType::String,
                enum_values: None,
                const_value: None,
                ..
            }
        ));
        // Nothing representable sits beside it, so the node still widens whole.
        assert!(matches!(
            schema_named(&ir, "BareConst"),
            SchemaNode::Unknown { .. }
        ));
        assert!(matches!(
            schema_named(&ir, "PropertyNamesWithProperties"),
            SchemaNode::Object { properties, .. } if properties.len() == 1
        ));
        assert!(matches!(
            schema_named(&ir, "PrefixItemsWithItems"),
            SchemaNode::Array { .. }
        ));
        assert!(matches!(
            schema_named(&ir, "DependentRequiredWithProperties"),
            SchemaNode::Object { properties, dependent_required, .. }
                if properties.len() == 2 && dependent_required.is_empty()
        ));
        // An applicator alone is a representable sibling, matching the guard the soft list uses.
        assert!(matches!(
            schema_named(&ir, "ConstWithApplicatorOnly"),
            SchemaNode::OneOf { branches, .. } if branches.len() == 2
        ));
        // A `type` array is the type declaration rather than a droppable conjunct, so this shape
        // keeps widening whole even though `minLength` would satisfy the sibling guard. The array
        // is what it names, not whichever keyword was found first.
        assert!(matches!(
            schema_named(&ir, "ConstOnATypeArray"),
            SchemaNode::Unknown { reason, .. } if reason == "OpenAPI 3.0 does not support type array"
        ));
        // Both keywords are named, and the one that decided the widening says so: the `const` line
        // promises a preserved sibling, which is true of every node except this one.
        let reported_pointers = sink
            .as_slice()
            .iter()
            .filter(|diagnostic| diagnostic.code == CODE_UNSUPPORTED)
            .filter_map(|diagnostic| diagnostic.json_pointer.as_deref())
            .collect::<Vec<_>>();
        for pointer in [
            "/components/schemas/ConstOnATypeArray/const",
            "/components/schemas/ConstOnATypeArray/type",
        ] {
            assert!(
                reported_pointers.contains(&pointer),
                "{reported_pointers:#?}"
            );
        }
        assert!(matches!(
            schema_named(&ir, "TwoKeywordsOnOneNode"),
            SchemaNode::Array { .. }
        ));
        // Two of the dropped keywords scope a sibling rather than standing beside it:
        // `additionalProperties` governs only the keys no pattern matched, and `items` only the
        // indices beyond the tuple prefix. Carrying either through unchanged after its scope grew
        // would leave the emitted type NARROWER than the document, which is the one direction a
        // dropped keyword may never move it, so the rescoped sibling widens instead.
        assert!(matches!(
            schema_named(&ir, "PatternPropertiesBesideAdditionalProperties"),
            SchemaNode::Object {
                additional_properties: AdditionalProperties::Allowed(None),
                ..
            }
        ));
        assert!(matches!(
            schema_named(&ir, "PrefixItemsBesideItems"),
            SchemaNode::Array { items, .. } if matches!(**items, SchemaNode::Any { .. })
        ));
        // A dropped keyword that scopes nothing leaves its sibling exactly as declared: `contains`
        // asserts that some element matches while `items` still governs every index.
        assert!(matches!(
            schema_named(&ir, "TwoKeywordsOnOneNode"),
            SchemaNode::Array { items, .. }
                if matches!(**items, SchemaNode::Primitive { ty: PrimitiveType::String, .. })
        ));
        // 3.0 has no `const`, so the object carries no finite constraint at all. A constraint
        // holding neither an enum nor a const value would assert a restriction the document did
        // not make in a dialect that cannot express it.
        assert!(matches!(
            schema_named(&ir, "ConstOnAnObject"),
            SchemaNode::Object { finite: None, .. }
        ));
        // Two applicators and no typed content lower to a conjunction whose typed half is never
        // emitted. The rejected keyword has to travel on the wrapper, or the validators artifact
        // ships a complete-looking check for a constraint it cannot express.
        assert!(matches!(
            schema_named(&ir, "TwoApplicatorsAndNoTypedHalf"),
            SchemaNode::AllOf { .. }
        ));

        // Every preserved node still reports the keyword, and still refuses a validator check for
        // the constraint it dropped.
        let reported = sink
            .as_slice()
            .iter()
            .filter(|diagnostic| diagnostic.code == CODE_UNSUPPORTED)
            .count();
        // One keyword per schema, except `TwoKeywordsOnOneNode` and `ConstOnATypeArray`: every
        // unsupported keyword on an object is reported, not only the first one found, and the
        // `type` array is reported beside the keyword rather than only in its absence.
        assert_eq!(reported, 14, "{:#?}", sink.as_slice());
        for name in [
            "ConstWithType",
            "PropertyNamesWithProperties",
            "PrefixItemsWithItems",
            "DependentRequiredWithProperties",
            "ConstWithApplicatorOnly",
            "TwoKeywordsOnOneNode",
            "PatternPropertiesBesideAdditionalProperties",
            "PrefixItemsBesideItems",
            "ConstOnAnObject",
            "TwoApplicatorsAndNoTypedHalf",
        ] {
            assert!(
                !schema_named(&ir, name)
                    .meta()
                    .rejected_validation_keywords
                    .is_empty(),
                "{name}"
            );
        }
    }

    #[test]
    fn exhausted_domains_clear_nullability_on_every_lowering_path() {
        let document = schemas_doc(
            "3.0.4",
            json!({
                "Scalar": { "type": "string", "nullable": true, "enum": [false] },
                "Empty": { "type": "string", "nullable": true, "enum": [] }
            }),
        );
        let (_temp, ir, _sink) = parse_value(&document);
        for schema in &ir.schemas {
            assert!(matches!(schema.schema, SchemaNode::Never { .. }));
            assert!(!schema.schema.is_nullable(), "{}", schema.name);
        }

        let document = schemas_doc(
            "3.1.0",
            json!({
                "TypeArray": { "type": ["string", "null"], "enum": [false] },
                "Tuple": {
                    "type": ["array", "null"],
                    "prefixItems": [{ "type": "string" }],
                    "enum": [false]
                }
            }),
        );
        let (_temp, ir, sink) = parse_value(&document);
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        for schema in &ir.schemas {
            assert!(matches!(schema.schema, SchemaNode::Never { .. }));
            assert!(!schema.schema.is_nullable(), "{}", schema.name);
        }
    }

    #[test]
    fn empty_schema_enum_obeys_version_rule_and_lowers_to_never() {
        for (version, severity, rule) in [
            ("3.0.3", Severity::Error, "OpenAPI 3.0 (MUST)"),
            ("3.1.0", Severity::Warning, "OpenAPI 3.1 or later (SHOULD)"),
        ] {
            let document = schemas_doc(
                version,
                json!({
                    "Empty": {
                        "type": "string",
                        "enum": []
                    }
                }),
            );
            let (_temp, ir, sink) = parse_value(&document);
            let diagnostics = sink
                .as_slice()
                .iter()
                .filter(|diagnostic| diagnostic.code == CODE_ENUM_RULE_14)
                .collect::<Vec<_>>();
            assert_eq!(diagnostics.len(), 1, "{version}: {:#?}", sink.as_slice());
            assert_eq!(diagnostics[0].severity, severity);
            assert!(diagnostics[0].message.contains(rule));
            assert_eq!(
                diagnostics[0].json_pointer.as_deref(),
                Some("/components/schemas/Empty/enum")
            );
            assert!(matches!(ir.schemas[0].schema, SchemaNode::Never { .. }));
        }
    }

    /// A document whose `$defs` entry and `components.schemas` entry can be made to collide.
    ///
    /// The operation references both, because an unreferenced component is pruned before name
    /// allocation runs and a pruned schema cannot collide with anything.
    fn entry_defs_document(definition_name: &str, component_name: Option<&str>) -> Value {
        let mut schemas = Map::new();
        let mut operation = json!({
            "responses": {
                "200": {
                    "description": "ok",
                    "content": {
                        "application/json": {
                            "schema": { "$ref": format!("#/$defs/{definition_name}") }
                        }
                    }
                }
            }
        });
        if let Some(component_name) = component_name {
            schemas.insert(component_name.to_owned(), json!({ "type": "integer" }));
            operation["requestBody"] = json!({
                "content": {
                    "application/json": {
                        "schema": { "$ref": format!("#/components/schemas/{component_name}") }
                    }
                }
            });
        }
        json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": { "/value": { "get": operation } },
            "$defs": {
                definition_name: { "type": "string" }
            },
            "components": { "schemas": schemas }
        })
    }

    #[test]
    fn entry_defs_reference_materializes_a_named_schema() {
        let document = entry_defs_document("Foo", None);
        let (_temp, files, sink) = compile_value(&document);

        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        let paths = files
            .expect("entry definition emits")
            .into_iter()
            .map(|file| file.relative_path)
            .collect::<Vec<_>>();
        assert!(
            paths.contains(&"types/components/foo.ts".to_owned()),
            "{paths:#?}"
        );
    }

    #[test]
    fn entry_defs_exact_name_collision_reports_oasts1202() {
        let document = entry_defs_document("Foo", Some("Foo"));
        let (_temp, files, sink) = compile_value(&document);

        assert!(files.is_none(), "exact collision must suppress output");
        let diagnostics = sink.as_slice();
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == "OASTS3002"),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn entry_defs_case_only_identifier_difference_allocates_both() {
        let document = entry_defs_document("FOO", Some("Foo"));
        let (_temp, ir, sink) = parse_value(&document);

        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        let names = ir
            .schemas
            .iter()
            .map(|schema| schema.name.as_str())
            .collect::<HashSet<_>>();
        assert_eq!(names, ["FOO", "Foo"].into_iter().collect());
    }

    #[test]
    fn parameter_ref_chain_resolves_to_concrete_parameter() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/pets": {
                    "get": {
                        "parameters": [{ "$ref": "#/components/parameters/A" }],
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            },
            "components": {
                "parameters": {
                    "A": { "$ref": "#/components/parameters/B" },
                    "B": {
                        "name": "limit",
                        "in": "query",
                        "schema": { "type": "integer" }
                    }
                }
            }
        });
        let (_temp, ir, sink) = parse_value(&document);

        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        assert_eq!(ir.operations[0].parameters.len(), 1);
        assert_eq!(ir.operations[0].parameters[0].name, "limit");
    }

    #[test]
    fn paths_and_webhooks_skip_specification_extensions() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "x-internal": "some string",
                "/pets": {
                    "get": { "responses": { "204": { "description": "ok" } } }
                }
            },
            "webhooks": {
                "x-internal": "some string",
                "pet.created": {
                    "post": { "responses": { "204": { "description": "ok" } } }
                }
            }
        });
        let (_temp, ir, sink) = parse_value(&document);

        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        assert_eq!(ir.operations.len(), 1);
        assert_eq!(ir.webhooks.len(), 1);
        assert_eq!(ir.webhooks[0].name, "pet.created");
    }

    #[test]
    fn responses_skip_specification_extensions() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/pets": {
                    "get": {
                        "responses": {
                            "x-internal": "some string",
                            "204": { "description": "ok" }
                        }
                    }
                }
            }
        });
        let (_temp, ir, sink) = parse_value(&document);

        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        assert_eq!(ir.operations[0].responses.len(), 1);
        assert_eq!(
            ir.operations[0].responses[0].status,
            ResponseStatus::Exact("204".to_owned())
        );
    }

    #[test]
    fn callbacks_skip_specification_extensions() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/subscribe": {
                    "post": {
                        "callbacks": {
                            "delivery": {
                                "x-internal": "some string",
                                "{$request.body#/callbackUrl}": {
                                    "post": {
                                        "responses": { "204": { "description": "ok" } }
                                    }
                                }
                            }
                        },
                        "responses": { "202": { "description": "accepted" } }
                    }
                }
            }
        });
        let (_temp, ir, sink) = parse_value(&document);

        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        assert_eq!(ir.operations[0].callbacks[0].expressions.len(), 1);
        assert_eq!(
            ir.operations[0].callbacks[0].expressions[0].expression,
            "{$request.body#/callbackUrl}"
        );
    }

    #[test]
    fn absent_operation_responses_follow_version_requirement() {
        let document = |version| {
            json!({
                "openapi": version,
                "info": { "title": "t", "version": "1" },
                "paths": { "/pets": { "get": {} } }
            })
        };

        let (_temp, ir, sink) = parse_value(&document("3.1.0"));
        assert!(sink.as_slice().is_empty(), "{:#?}", sink.as_slice());
        assert!(ir.operations[0].responses.is_empty());

        let (_temp, ir, sink) = parse_value(&document("3.0.3"));
        assert!(ir.operations[0].responses.is_empty());
        assert!(sink.as_slice().iter().any(|diagnostic| {
            diagnostic.code == CODE_SHAPE
                && diagnostic.json_pointer.as_deref() == Some("/paths/~1pets/get")
                && diagnostic.message == "operation is missing responses"
        }));
    }

    #[test]
    fn operation_refs_are_diagnosed_once_and_never_enter_the_ir() {
        let document = json!({
            "openapi": "3.0.4",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/pure/{id}": {
                    "get": { "$ref": "#/x-operation" }
                },
                "/siblings/{id}": {
                    "put": {
                        "$ref": "#/x-operation",
                        "responses": []
                    }
                }
            },
            "x-operation": {
                "parameters": [
                    {
                        "name": "id",
                        "in": "path",
                        "required": true,
                        "schema": { "type": "string" }
                    }
                ],
                "responses": { "204": { "description": "ok" } }
            }
        });
        let (_temp, ir, sink) = parse_value(&document);

        assert!(ir.operations.is_empty());
        let diagnostics = sink.as_slice();
        assert_eq!(diagnostics.len(), 2, "{diagnostics:#?}");
        assert!(diagnostics.iter().all(|diagnostic| {
            diagnostic.code == CODE_OPERATION_REF
                && diagnostic.message
                    == "OpenAPI defines '$ref' on a Path Item Object but not on an Operation Object; bundle the document before compiling, or place '$ref' on the whole path item when its target is a Path Item Object"
        }));
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.json_pointer.as_deref() == Some("/paths/~1pure~1{id}/get")
        }));
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.json_pointer.as_deref() == Some("/paths/~1siblings~1{id}/put")
        }));
    }

    #[test]
    fn callback_and_webhook_operation_refs_use_the_same_rejection() {
        let document = json!({
            "openapi": "3.1.1",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/subscribe": {
                    "post": {
                        "callbacks": {
                            "delivery": {
                                "{$request.body#/callbackUrl}": {
                                    "post": { "$ref": "#/x-operation" }
                                }
                            }
                        },
                        "responses": { "202": { "description": "accepted" } }
                    }
                }
            },
            "webhooks": {
                "audit": {
                    "put": {
                        "$ref": "#/x-operation",
                        "responses": { "204": { "description": "ignored sibling" } }
                    }
                }
            },
            "x-operation": {
                "responses": { "204": { "description": "ok" } }
            }
        });
        let (_temp, ir, sink) = parse_value(&document);

        assert_eq!(ir.operations.len(), 1);
        assert!(
            ir.operations[0].callbacks[0].expressions[0]
                .operations
                .is_empty()
        );
        assert_eq!(ir.webhooks.len(), 1);
        assert!(ir.webhooks[0].operations.is_empty());
        let diagnostics = sink
            .as_slice()
            .iter()
            .filter(|diagnostic| diagnostic.code == CODE_OPERATION_REF)
            .collect::<Vec<_>>();
        assert_eq!(diagnostics.len(), 2, "{:#?}", sink.as_slice());
        assert_eq!(sink.as_slice().len(), diagnostics.len());
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.json_pointer.as_deref()
                == Some(
                    "/paths/~1subscribe/post/callbacks/delivery/{$request.body#~1callbackUrl}/post",
                )
        }));
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.json_pointer.as_deref() == Some("/webhooks/audit/put")
        }));
    }

    #[test]
    fn empty_operation_responses_are_shape_errors_in_both_versions() {
        for version in ["3.0.3", "3.1.0"] {
            let document = json!({
                "openapi": version,
                "info": { "title": "t", "version": "1" },
                "paths": { "/pets": { "get": { "responses": {} } } }
            });
            let (_temp, ir, sink) = parse_value(&document);

            assert!(ir.operations[0].responses.is_empty());
            assert!(sink.as_slice().iter().any(|diagnostic| {
                diagnostic.code == CODE_SHAPE
                    && diagnostic.json_pointer.as_deref() == Some("/paths/~1pets/get/responses")
                    && diagnostic.message == "responses object must declare at least one response"
            }));
        }
    }

    #[test]
    fn extension_only_operation_responses_are_shape_errors() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/pets": {
                    "get": { "responses": { "x-internal": "some string" } }
                }
            }
        });
        let (_temp, ir, sink) = parse_value(&document);

        assert!(ir.operations[0].responses.is_empty());
        assert!(sink.as_slice().iter().any(|diagnostic| {
            diagnostic.code == CODE_SHAPE
                && diagnostic.json_pointer.as_deref() == Some("/paths/~1pets/get/responses")
                && diagnostic.message == "responses object must declare at least one response"
        }));
    }

    #[test]
    fn webhooks_parse_methods_and_ref_path_items() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {},
            "webhooks": {
                "invoice.created": {
                    "get": {
                        "responses": { "200": { "description": "ok" } }
                    },
                    "post": {
                        "requestBody": {
                            "content": {
                                "application/json": { "schema": { "type": "string" } }
                            }
                        },
                        "responses": { "202": { "description": "accepted" } }
                    }
                },
                "invoice.deleted": { "$ref": "#/components/pathItems/DeletedHook" }
            },
            "components": {
                "pathItems": {
                    "DeletedHook": {
                        "put": {
                            "requestBody": {
                                "content": {
                                    "application/json": { "schema": { "type": "integer" } }
                                }
                            },
                            "responses": { "204": { "description": "deleted" } }
                        }
                    }
                }
            }
        });
        let (_temp, ir, sink) = parse_value(&document);

        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        assert_eq!(
            ir.webhooks
                .iter()
                .map(|webhook| webhook.name.as_str())
                .collect::<Vec<_>>(),
            ["invoice.created", "invoice.deleted"]
        );
        assert_eq!(
            ir.webhooks[0]
                .operations
                .iter()
                .map(|operation| operation.method.as_str())
                .collect::<Vec<_>>(),
            ["get", "post"]
        );
        assert!(
            ir.webhooks
                .iter()
                .flat_map(|webhook| &webhook.operations)
                .all(|operation| operation.path_template.is_empty()
                    && !operation.responses.is_empty())
        );
        assert!(ir.webhooks[0].operations[1].request_body.is_some());
        assert!(ir.webhooks[1].operations[0].request_body.is_some());
    }

    #[test]
    fn webhooks_on_30_warn_and_drop() {
        let document = json!({
            "openapi": "3.0.3",
            "info": { "title": "t", "version": "1" },
            "paths": {},
            "webhooks": {
                "ignored": {
                    "post": { "responses": { "204": { "description": "ok" } } }
                }
            }
        });
        let (_temp, ir, sink) = parse_value(&document);

        assert!(ir.webhooks.is_empty());
        let diagnostic = sink
            .as_slice()
            .iter()
            .find(|diagnostic| diagnostic.code == CODE_WEBHOOKS_VERSION)
            .expect("webhooks version warning");
        assert_eq!(diagnostic.severity, Severity::Warning);
        assert_eq!(diagnostic.json_pointer.as_deref(), Some("/webhooks"));
        assert_eq!(
            diagnostic.message,
            "top-level 'webhooks' requires OpenAPI 3.1 and is ignored"
        );
    }

    #[test]
    fn webhook_with_no_operations_is_kept() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {},
            "webhooks": {
                "documented": { "description": "No operation yet." }
            }
        });
        let (_temp, ir, sink) = parse_value(&document);

        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        assert_eq!(ir.webhooks.len(), 1);
        assert_eq!(ir.webhooks[0].name, "documented");
        assert!(ir.webhooks[0].operations.is_empty());
    }

    #[test]
    fn malformed_webhook_and_callback_maps_are_diagnosed_and_dropped() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/subscribe": {
                    "post": {
                        "callbacks": [],
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            },
            "webhooks": { "invalid": 7 }
        });
        let (_temp, ir, sink) = parse_value(&document);

        assert!(ir.webhooks.is_empty());
        assert!(ir.operations[0].callbacks.is_empty());
        assert!(sink.as_slice().iter().any(|diagnostic| {
            diagnostic.code == CODE_SHAPE
                && diagnostic.json_pointer.as_deref() == Some("/webhooks/invalid")
        }));
        assert!(sink.as_slice().iter().any(|diagnostic| {
            diagnostic.code == CODE_SHAPE
                && diagnostic.json_pointer.as_deref() == Some("/paths/~1subscribe/post/callbacks")
        }));

        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/subscribe": {
                    "post": {
                        "callbacks": { "invalid": 7 },
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            },
            "webhooks": []
        });
        let (_temp, ir, sink) = parse_value(&document);

        assert!(ir.webhooks.is_empty());
        assert!(ir.operations[0].callbacks.is_empty());
        assert!(sink.as_slice().iter().any(|diagnostic| {
            diagnostic.code == CODE_SHAPE && diagnostic.json_pointer.as_deref() == Some("/webhooks")
        }));
        assert!(sink.as_slice().iter().any(|diagnostic| {
            diagnostic.code == CODE_SHAPE
                && diagnostic.json_pointer.as_deref()
                    == Some("/paths/~1subscribe/post/callbacks/invalid")
        }));
    }

    #[test]
    fn callbacks_parse_expressions_in_order() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/subscribe": {
                    "post": {
                        "callbacks": {
                            "delivery.status": {
                                "{$request.body#/callbackUrl}": {
                                    "post": {
                                        "responses": { "202": { "description": "accepted" } }
                                    }
                                },
                                "{$request.query.fallback}": {
                                    "get": {
                                        "responses": { "200": { "description": "ok" } }
                                    }
                                }
                            },
                            "audit-log": { "$ref": "#/components/callbacks/Audit" }
                        },
                        "responses": { "201": { "description": "subscribed" } }
                    }
                }
            },
            "components": {
                "callbacks": {
                    "Audit": {
                        "{$request.header.X-Audit-Url}": {
                            "put": {
                                "responses": { "204": { "description": "recorded" } }
                            }
                        }
                    }
                }
            }
        });
        let (_temp, ir, sink) = parse_value(&document);

        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        let callbacks = &ir.operations[0].callbacks;
        assert_eq!(
            callbacks
                .iter()
                .map(|callback| callback.name.as_str())
                .collect::<Vec<_>>(),
            ["delivery.status", "audit-log"]
        );
        assert_eq!(
            callbacks[0]
                .expressions
                .iter()
                .map(|expression| expression.expression.as_str())
                .collect::<Vec<_>>(),
            ["{$request.body#/callbackUrl}", "{$request.query.fallback}"]
        );
        assert_eq!(callbacks[0].expressions[0].operations[0].method, "post");
        assert_eq!(callbacks[0].expressions[1].operations[0].method, "get");
        assert_eq!(callbacks[1].expressions[0].operations[0].method, "put");
        assert!(
            callbacks
                .iter()
                .flat_map(|callback| &callback.expressions)
                .flat_map(|expression| &expression.operations)
                .all(|operation| operation.path_template.is_empty())
        );
    }

    #[test]
    fn nested_callback_operations_parse() {
        let document = json!({
            "openapi": "3.0.3",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/subscribe": {
                    "post": {
                        "callbacks": {
                            "outer": {
                                "{$request.body#/outerUrl}": {
                                    "post": {
                                        "callbacks": {
                                            "inner": {
                                                "{$request.body#/innerUrl}": {
                                                    "get": {
                                                        "responses": {
                                                            "200": { "description": "ok" }
                                                        }
                                                    }
                                                }
                                            }
                                        },
                                        "responses": { "202": { "description": "accepted" } }
                                    }
                                }
                            }
                        },
                        "responses": { "201": { "description": "subscribed" } }
                    }
                }
            }
        });
        let (_temp, ir, sink) = parse_value(&document);

        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        let outer_operation = &ir.operations[0].callbacks[0].expressions[0].operations[0];
        assert_eq!(outer_operation.callbacks[0].name, "inner");
        let inner_operation = &outer_operation.callbacks[0].expressions[0].operations[0];
        assert_eq!(inner_operation.method, "get");
        assert!(inner_operation.callbacks.is_empty());
    }

    #[test]
    fn webhook_external_ref_materializes() {
        let temp = TempDir::new().expect("temp directory");
        let config = json!({
            "schemaVersion": 1,
            "input": { "path": "openapi.json" },
            "output": "generated"
        });
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {},
            "webhooks": {
                "external": {
                    "post": {
                        "callbacks": {
                            "nested": {
                                "{$request.body#/callbackUrl}": {
                                    "post": {
                                        "requestBody": {
                                            "content": {
                                                "application/json": {
                                                    "schema": {
                                                        "$ref": "schemas.json#/CallbackPayload"
                                                    }
                                                }
                                            }
                                        },
                                        "responses": {
                                            "204": { "description": "callback ok" }
                                        }
                                    }
                                }
                            }
                        },
                        "requestBody": {
                            "content": {
                                "application/json": {
                                    "schema": { "$ref": "schemas.json#/WebhookPayload" }
                                }
                            }
                        },
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });
        std::fs::write(
            temp.path().join("oasts.json"),
            serde_json::to_vec(&config).expect("config json"),
        )
        .expect("write config");
        std::fs::write(
            temp.path().join("openapi.json"),
            serde_json::to_vec(&document).expect("document json"),
        )
        .expect("write document");
        std::fs::write(
            temp.path().join("schemas.json"),
            br#"{"WebhookPayload":{"type":"object","properties":{"id":{"type":"string"}}},"CallbackPayload":{"type":"integer"}}"#,
        )
        .expect("write external schema");
        let resolved =
            load_single(Some(Path::new("oasts.json")), temp.path()).expect("resolved config");
        let mut load_sink = DiagnosticSink::new();
        let graph =
            load_graph(&resolved, &mut InputRecorder::off(), &mut load_sink).expect("graph");
        assert!(!load_sink.has_errors(), "{:#?}", load_sink.as_slice());
        let mut sink = DiagnosticSink::new();
        let ir = parse(&graph, &mut sink).expect("IR");

        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        let body = ir.webhooks[0].operations[0]
            .request_body
            .as_ref()
            .expect("webhook request body");
        assert!(matches!(body.media_types[0].schema, SchemaNode::Ref { .. }));
        assert!(ir.schemas.iter().any(|schema| {
            schema.name == "WebhookPayload" && matches!(schema.schema, SchemaNode::Object { .. })
        }));
        let callback_payload = ir
            .schemas
            .iter()
            .find(|schema| schema.name == "CallbackPayload")
            .expect("external callback schema materialized");
        assert!(matches!(
            callback_payload.schema,
            SchemaNode::Primitive {
                ty: PrimitiveType::Integer,
                ..
            }
        ));
    }

    #[test]
    fn operations_without_callbacks_have_empty_vec() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/plain": {
                    "get": { "responses": { "204": { "description": "ok" } } }
                }
            }
        });
        let (_temp, ir, sink) = parse_value(&document);

        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        assert!(ir.operations[0].callbacks.is_empty());
    }

    #[test]
    fn required_names_undefined_property_warns_oasts1111() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {},
            "components": {
                "schemas": {
                    "Thing": {
                        "type": "object",
                        "required": ["b", "a", "b", "declared"],
                        "properties": { "declared": { "type": "string" } }
                    }
                }
            }
        });
        let (_temp, ir, sink) = parse_value(&document);

        let warnings = sink
            .as_slice()
            .iter()
            .filter(|diagnostic| diagnostic.code == CODE_PHANTOM_REQUIRED)
            .collect::<Vec<_>>();
        assert_eq!(warnings.len(), 2);
        assert_eq!(warnings[0].severity, Severity::Warning);
        assert_eq!(warnings[1].severity, Severity::Warning);
        assert_eq!(
            warnings[0].message,
            "required lists property 'b' that is not defined in properties"
        );
        assert_eq!(
            warnings[1].message,
            "required lists property 'a' that is not defined in properties"
        );
        assert!(warnings.iter().all(|diagnostic| {
            diagnostic.json_pointer.as_deref() == Some("/components/schemas/Thing/required")
        }));
        assert!(matches!(
            &ir.schemas[0].schema,
            SchemaNode::Object { extra_required, .. }
                if extra_required == &["b".to_owned(), "a".to_owned()]
        ));
    }

    #[test]
    fn bare_required_stays_typeless_and_retains_presence_assertions() {
        let document = schemas_doc(
            "3.1.0",
            json!({ "Thing": { "required": ["value", "description", "value"] } }),
        );
        let (_temp, ir, sink) = parse_value(&document);

        assert!(sink.as_slice().is_empty(), "{:#?}", sink.as_slice());
        assert!(matches!(
            schema_named(&ir, "Thing"),
            SchemaNode::Any { meta }
                if meta.object_constraints().required
                    == ["value".to_owned(), "description".to_owned()]
        ));
    }

    #[test]
    fn schema_ref_collection_descends_into_validation_applicators() {
        let reference = |pointer: &str| {
            Box::new(SchemaNode::Ref {
                target: SchemaRef {
                    source_id: "external.json".to_owned(),
                    json_pointer: pointer.to_owned(),
                },
                meta: SchemaMeta::default(),
            })
        };
        let schema = SchemaNode::Any {
            meta: SchemaMeta {
                validation_applicators: Some(Box::new(ValidationApplicators {
                    not: Some(reference("/NotTarget")),
                    property_names: Some(reference("/NameTarget")),
                    pattern_properties: vec![PatternProperty {
                        pattern: "^x".to_owned(),
                        schema: *reference("/PatternTarget"),
                        type_key: Some(PatternPropertyKey::Prefix("x".to_owned())),
                    }],
                    contains: Some(Box::new(ContainsApplicator {
                        schema: reference("/ContainsTarget"),
                        min_contains: None,
                        max_contains: None,
                    })),
                    dependent_schemas: vec![("trigger".to_owned(), *reference("/DependentTarget"))],
                    conditional: Some(Box::new(ConditionalApplicator {
                        condition: reference("/IfTarget"),
                        then_schema: Some(reference("/ThenTarget")),
                        else_schema: Some(reference("/ElseTarget")),
                    })),
                    unevaluated_properties: Some(reference("/UnevaluatedPropertiesTarget")),
                    unevaluated_items: Some(reference("/UnevaluatedItemsTarget")),
                })),
                ..SchemaMeta::default()
            },
        };
        let mut refs = Vec::new();

        collect_schema_refs(&schema, &mut refs);

        assert_eq!(
            refs.iter()
                .map(|(target, _)| target.json_pointer.as_str())
                .collect::<Vec<_>>(),
            [
                "/NotTarget",
                "/NameTarget",
                "/PatternTarget",
                "/ContainsTarget",
                "/DependentTarget",
                "/IfTarget",
                "/ThenTarget",
                "/ElseTarget",
                "/UnevaluatedPropertiesTarget",
                "/UnevaluatedItemsTarget"
            ]
        );
    }

    #[test]
    fn schema_ref_collection_follows_only_the_conditional_branches_present() {
        let reference = |pointer: &str| {
            Box::new(SchemaNode::Ref {
                target: SchemaRef {
                    source_id: "external.json".to_owned(),
                    json_pointer: pointer.to_owned(),
                },
                meta: SchemaMeta::default(),
            })
        };
        let conditional = |then_schema, else_schema| SchemaNode::Any {
            meta: SchemaMeta {
                validation_applicators: Some(Box::new(ValidationApplicators {
                    conditional: Some(Box::new(ConditionalApplicator {
                        condition: reference("/IfTarget"),
                        then_schema,
                        else_schema,
                    })),
                    ..ValidationApplicators::default()
                })),
                ..SchemaMeta::default()
            },
        };
        let pointers = |schema: &SchemaNode| {
            let mut refs = Vec::new();
            collect_schema_refs(schema, &mut refs);
            refs.into_iter()
                .map(|(target, _)| target.json_pointer)
                .collect::<Vec<_>>()
        };

        assert_eq!(
            pointers(&conditional(Some(reference("/ThenTarget")), None)),
            ["/IfTarget", "/ThenTarget"]
        );
        assert_eq!(
            pointers(&conditional(None, Some(reference("/ElseTarget")))),
            ["/IfTarget", "/ElseTarget"]
        );
    }

    fn schemas_doc(version: &str, schemas: Value) -> Value {
        json!({
            "openapi": version,
            "info": { "title": "t", "version": "1" },
            "paths": {},
            "components": { "schemas": schemas }
        })
    }

    fn schema_named<'ir>(ir: &'ir Ir, name: &str) -> &'ir SchemaNode {
        ir.schemas
            .iter()
            .find(|schema| schema.name == name)
            .map(|schema| &schema.schema)
            .expect("named schema present")
    }

    fn ref_sibling_warnings(sink: &DiagnosticSink) -> Vec<&Diagnostic> {
        sink.as_slice()
            .iter()
            .filter(|diagnostic| diagnostic.code == CODE_REF_SIBLINGS)
            .collect()
    }

    fn unapplied_narrowing_warnings(sink: &DiagnosticSink) -> Vec<&Diagnostic> {
        sink.as_slice()
            .iter()
            .filter(|diagnostic| diagnostic.code == CODE_UNAPPLIED_NARROWING)
            .collect()
    }

    #[test]
    fn dynamic_reference_errors_name_the_keyword_and_retain_unknown_ir() {
        let document = schemas_doc(
            "3.1.0",
            json!({
                "BadRecursiveValue": { "$recursiveRef": "#other" },
                "MissingRecursiveAnchor": { "$recursiveRef": "#" },
                "BadDynamicShape": { "$dynamicRef": true },
                "BadRecursiveShape": { "$recursiveRef": 7 },
                "BrokenDynamicUri": { "$dynamicRef": "http://[" }
            }),
        );

        let (_temp, ir, sink) = parse_value(&document);

        for name in [
            "BadRecursiveValue",
            "MissingRecursiveAnchor",
            "BadDynamicShape",
            "BadRecursiveShape",
            "BrokenDynamicUri",
        ] {
            assert!(matches!(
                schema_named(&ir, name),
                SchemaNode::Unknown { .. }
            ));
        }
        for (code, pointer) in [
            (
                CODE_RECURSIVE_REF_VALUE,
                "/components/schemas/BadRecursiveValue/$recursiveRef",
            ),
            (
                CODE_RECURSIVE_REF_TARGET,
                "/components/schemas/MissingRecursiveAnchor/$recursiveRef",
            ),
            (
                CODE_SHAPE,
                "/components/schemas/BadDynamicShape/$dynamicRef",
            ),
            (
                CODE_SHAPE,
                "/components/schemas/BadRecursiveShape/$recursiveRef",
            ),
            (
                CODE_RECURSIVE_REF_TARGET,
                "/components/schemas/BrokenDynamicUri/$dynamicRef",
            ),
        ] {
            assert!(sink.as_slice().iter().any(|diagnostic| {
                diagnostic.code == code && diagnostic.json_pointer.as_deref() == Some(pointer)
            }));
        }
    }

    #[test]
    fn dynamic_references_remain_rejected_but_preserve_typed_siblings_in_openapi_30() {
        let document = schemas_doc(
            "3.0.3",
            json!({
                "Dynamic": { "$dynamicRef": "#Node", "type": "string" },
                "Recursive": { "$recursiveRef": "#", "type": "string" }
            }),
        );

        let (_temp, ir, sink) = parse_value(&document);

        assert!(matches!(
            schema_named(&ir, "Dynamic"),
            SchemaNode::Primitive { .. }
        ));
        assert!(matches!(
            schema_named(&ir, "Recursive"),
            SchemaNode::Primitive { .. }
        ));
        assert_eq!(
            sink.as_slice()
                .iter()
                .filter(|diagnostic| diagnostic.code == CODE_UNSUPPORTED)
                .count(),
            2
        );
    }

    #[test]
    fn static_dynamic_references_lower_to_their_exact_schema_targets() {
        let document = schemas_doc(
            "3.1.0",
            json!({
                "PlainTarget": { "$anchor": "Plain", "type": "string" },
                "BookendedAsPlain": { "$dynamicRef": "#Plain" },
                "DynamicTarget": {
                    "$id": "https://example.invalid/dynamic",
                    "$dynamicAnchor": "Node",
                    "type": "object",
                    "properties": {
                        "next": { "$dynamicRef": "#Node" }
                    }
                },
                "RecursiveTarget": {
                    "$id": "https://example.invalid/recursive",
                    "$recursiveAnchor": true,
                    "type": "object",
                    "properties": {
                        "next": { "$recursiveRef": "#" }
                    }
                },
                "RecursivePlain": {
                    "$id": "https://example.invalid/recursive-plain",
                    "$recursiveAnchor": false,
                    "type": "object",
                    "properties": {
                        "next": { "$recursiveRef": "#" }
                    }
                }
            }),
        );

        let (_temp, ir, sink) = parse_value(&document);

        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        let mut refs = Vec::new();
        collect_schema_refs(schema_named(&ir, "BookendedAsPlain"), &mut refs);
        assert_eq!(refs[0].0.json_pointer, "/components/schemas/PlainTarget");

        for name in ["DynamicTarget", "RecursiveTarget", "RecursivePlain"] {
            let mut refs = Vec::new();
            collect_schema_refs(schema_named(&ir, name), &mut refs);
            assert!(
                refs.iter()
                    .any(|(target, _)| target.json_pointer == format!("/components/schemas/{name}")),
                "{name}: {refs:?}"
            );
        }
    }

    #[test]
    fn recursive_ref_without_id_targets_the_nearest_lexical_anchor() {
        let document = schemas_doc(
            "3.1.0",
            json!({
                "LexicalOuter": {
                    "$recursiveAnchor": true,
                    "type": "object",
                    "properties": {
                        "inner": {
                            "$recursiveAnchor": true,
                            "type": "object",
                            "properties": {
                                "next": { "$recursiveRef": "#" }
                            }
                        }
                    }
                }
            }),
        );

        let (_temp, ir, sink) = parse_value(&document);

        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        let mut refs = Vec::new();
        collect_schema_refs(schema_named(&ir, "LexicalOuter"), &mut refs);
        assert!(refs.iter().any(|(target, _)| {
            target.json_pointer == "/components/schemas/LexicalOuter/properties/inner"
        }));
    }

    #[test]
    fn path_dependent_dynamic_references_warn_and_widen_to_unknown() {
        let document = schemas_doc(
            "3.1.0",
            json!({
                "DynamicFirst": {
                    "$id": "https://example.invalid/dynamic-first",
                    "$dynamicAnchor": "Node",
                    "type": "object",
                    "properties": {
                        "next": { "$dynamicRef": "#Node" }
                    }
                },
                "DynamicSecond": {
                    "$id": "https://example.invalid/dynamic-second",
                    "$dynamicAnchor": "Node"
                },
                "RecursiveFirst": {
                    "$id": "https://example.invalid/recursive-first",
                    "$recursiveAnchor": true,
                    "type": "object",
                    "properties": {
                        "next": { "$recursiveRef": "#" }
                    }
                },
                "RecursiveSecond": {
                    "$id": "https://example.invalid/recursive-second",
                    "$recursiveAnchor": true
                }
            }),
        );

        let (_temp, ir, sink) = parse_value(&document);

        for (name, pointer) in [
            (
                "DynamicFirst",
                "/components/schemas/DynamicFirst/properties/next/$dynamicRef",
            ),
            (
                "RecursiveFirst",
                "/components/schemas/RecursiveFirst/properties/next/$recursiveRef",
            ),
        ] {
            assert!(
                matches!(schema_named(&ir, name), SchemaNode::Object { properties, .. }
                if properties.iter().any(|(property, schema, _)|
                    property == "next" && matches!(schema, SchemaNode::Unknown { .. })))
            );
            let warning = sink
                .as_slice()
                .iter()
                .find(|diagnostic| {
                    diagnostic.code == CODE_DYNAMIC_SCOPE
                        && diagnostic.json_pointer.as_deref() == Some(pointer)
                })
                .expect("path-dependent reference should warn");
            assert_eq!(warning.severity, Severity::Warning);
            assert!(warning.message.contains("2 schema resources"));
        }
    }

    #[test]
    fn allof_with_sibling_properties_lowers_to_conjunction() {
        // allOf beside sibling `properties`/`required` is a conjunction: the sibling object shape is
        // a real branch parsed by the typed path, ordered last after the flattened allOf branches.
        let document = schemas_doc(
            "3.1.0",
            json!({
                "Base": { "type": "object", "properties": { "id": { "type": "string" } } },
                "Thing": {
                    "allOf": [{ "$ref": "#/components/schemas/Base" }],
                    "properties": { "name": { "type": "string" } },
                    "required": ["name"]
                }
            }),
        );
        let (_temp, ir, sink) = parse_value(&document);
        assert!(!sink.has_errors(), "{:?}", sink.as_slice());
        // [flattened allOf branch: Ref, typed piece: Object] — typed piece last.
        assert!(matches!(
            schema_named(&ir, "Thing"),
            SchemaNode::AllOf { branches, .. }
                if branches.len() == 2
                    && matches!(branches[0], SchemaNode::Ref { .. })
                    && matches!(
                        &branches[1],
                        SchemaNode::Object { properties, .. }
                            if properties.iter().any(|(name, _, prop)| name == "name" && prop.required)
                    )
        ));
    }

    #[test]
    fn lowered_anyof_conjunction_carries_discriminator() {
        // An `anyOf` beside a typed sibling lowers to a conjunction; the discriminator must ride
        // along on the lowered `anyOf`, exactly as it does for `oneOf`.
        let document = schemas_doc(
            "3.1.0",
            json!({
                "A": { "type": "object" },
                "B": { "type": "object" },
                "Wrapped": {
                    "anyOf": [{ "$ref": "#/components/schemas/A" }, { "$ref": "#/components/schemas/B" }],
                    "type": "object",
                    "properties": { "kind": { "type": "string" } },
                    "discriminator": { "propertyName": "kind" }
                }
            }),
        );
        let (_temp, ir, _sink) = parse_value(&document);
        assert!(matches!(
            schema_named(&ir, "Wrapped"),
            SchemaNode::AllOf { branches, .. }
                if branches.iter().any(|branch| matches!(
                    branch,
                    SchemaNode::AnyOf { discriminator: Some(discriminator), .. }
                        if discriminator.property_name == "kind"
                ))
        ));
    }

    #[test]
    fn oneof_and_anyof_conjunction_carries_single_discriminator() {
        // When oneOf, anyOf, and a discriminator coexist, the lowered conjunction attaches the
        // discriminator to the oneOf branch only (the conventional carrier). Attaching it to both
        // synthetic branches would run the downstream proof — and its OASTS4202 diagnostic — twice.
        let document = schemas_doc(
            "3.1.0",
            json!({
                "A": { "type": "object" },
                "B": { "type": "object" },
                "Wrapped": {
                    "oneOf": [{ "$ref": "#/components/schemas/A" }, { "$ref": "#/components/schemas/B" }],
                    "anyOf": [{ "$ref": "#/components/schemas/A" }, { "$ref": "#/components/schemas/B" }],
                    "discriminator": { "propertyName": "kind" }
                }
            }),
        );
        let (_temp, ir, _sink) = parse_value(&document);
        // The oneOf branch carries the discriminator; the anyOf branch does not; exactly one branch
        // bears it, so the downstream proof runs once.
        assert!(matches!(
            schema_named(&ir, "Wrapped"),
            SchemaNode::AllOf { branches, .. }
                if branches.iter().any(|branch| matches!(
                    branch,
                    SchemaNode::OneOf { discriminator: Some(discriminator), .. }
                        if discriminator.property_name == "kind"
                ))
                    && branches.iter().any(|branch| matches!(
                        branch,
                        SchemaNode::AnyOf { discriminator: None, .. }
                    ))
                    && branches
                        .iter()
                        .filter(|branch| matches!(
                            branch,
                            SchemaNode::OneOf { discriminator: Some(_), .. }
                                | SchemaNode::AnyOf { discriminator: Some(_), .. }
                        ))
                        .count()
                        == 1
        ));
    }

    #[test]
    fn ref_with_structural_sibling_lowers_in_31() {
        // OpenAPI 3.1 treats `$ref` as one keyword among many, so a structural sibling composes.
        let document = schemas_doc(
            "3.1.0",
            json!({
                "Base": { "type": "object", "properties": { "id": { "type": "string" } } },
                "Thing": {
                    "$ref": "#/components/schemas/Base",
                    "properties": { "name": { "type": "string" } }
                }
            }),
        );
        let (_temp, ir, sink) = parse_value(&document);
        assert!(matches!(
            schema_named(&ir, "Thing"),
            SchemaNode::AllOf { branches, .. }
                if branches.len() == 2
                    && matches!(branches[0], SchemaNode::Ref { .. })
                    && matches!(branches[1], SchemaNode::Object { .. })
        ));
        assert!(
            ref_sibling_warnings(&sink).is_empty(),
            "3.1 composes silently"
        );
    }

    #[test]
    fn ref_with_structural_sibling_warns_and_ignores_in_30() {
        // OpenAPI 3.0 substitutes the Reference Object, dropping siblings; the structural sibling
        // earns exactly one OASTS2212 warning at the node pointer, and the node stays a plain Ref.
        let document = schemas_doc(
            "3.0.3",
            json!({
                "Base": { "type": "object", "properties": { "id": { "type": "string" } } },
                "Thing": {
                    "$ref": "#/components/schemas/Base",
                    "properties": { "name": { "type": "string" } }
                }
            }),
        );
        let (_temp, ir, sink) = parse_value(&document);
        assert!(matches!(schema_named(&ir, "Thing"), SchemaNode::Ref { .. }));
        let warnings = ref_sibling_warnings(&sink);
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].severity, Severity::Warning);
        assert_eq!(
            warnings[0].json_pointer.as_deref(),
            Some("/components/schemas/Thing")
        );
    }

    #[test]
    fn ref_with_annotation_sibling_no_warning_in_30() {
        // Annotating a ref is legitimate in 3.0, so a pure-annotation sibling is silent.
        let document = schemas_doc(
            "3.0.3",
            json!({
                "Base": { "type": "object", "properties": { "id": { "type": "string" } } },
                "Thing": { "$ref": "#/components/schemas/Base", "description": "a thing" }
            }),
        );
        let (_temp, ir, sink) = parse_value(&document);
        assert!(matches!(schema_named(&ir, "Thing"), SchemaNode::Ref { .. }));
        assert!(ref_sibling_warnings(&sink).is_empty());
    }

    #[test]
    fn ref_with_constraint_sibling_drops_validation_applicators_in_30() {
        let document = schemas_doc(
            "3.0.3",
            json!({
                "Base": { "type": "string" },
                "Thing": {
                    "$ref": "#/components/schemas/Base",
                    "not": { "type": "number" }
                }
            }),
        );
        let (_temp, ir, _sink) = parse_value(&document);
        let thing = schema_named(&ir, "Thing");

        assert!(matches!(thing, SchemaNode::Ref { .. }));
        assert!(thing.meta().validation_applicators.is_none());
    }

    #[test]
    fn single_applicator_shape_unchanged() {
        // The determinism guard: a single-piece schema parses to exactly its historical node, never
        // wrapped in a synthetic AllOf and never meta-split.
        let document = schemas_doc(
            "3.1.0",
            json!({
                "Base": { "type": "object", "properties": { "id": { "type": "string" } } },
                "PlainAllOf": { "allOf": [{ "$ref": "#/components/schemas/Base" }] },
                "PlainOneOf": { "oneOf": [{ "type": "string" }, { "type": "number" }] },
                "PlainObject": {
                    "type": "object",
                    "properties": { "x": { "type": "string" } },
                    "description": "d"
                },
                "PlainRef": { "$ref": "#/components/schemas/Base" }
            }),
        );
        let (_temp, ir, sink) = parse_value(&document);
        assert!(!sink.has_errors(), "{:?}", sink.as_slice());
        assert!(matches!(
            schema_named(&ir, "PlainAllOf"),
            SchemaNode::AllOf { branches, .. } if branches.len() == 1
        ));
        assert!(matches!(
            schema_named(&ir, "PlainOneOf"),
            SchemaNode::OneOf { .. }
        ));
        // Docs stay on the node — no split happened.
        assert!(matches!(
            schema_named(&ir, "PlainObject"),
            SchemaNode::Object { meta, .. } if meta.docs.description.as_deref() == Some("d")
        ));
        assert!(matches!(
            schema_named(&ir, "PlainRef"),
            SchemaNode::Ref { .. }
        ));
    }

    #[test]
    fn allof_sibling_constraint_lands_on_typed_branch() {
        // {allOf:[...], minLength:3}: the human-readable constraint documents the wrapper exactly
        // once, while the structured constraint rides the typed branch (validators enforce it
        // there) and is absent from the wrapper — the meta split, checked structurally.
        let document = schemas_doc(
            "3.1.0",
            json!({
                "Base": { "type": "object", "properties": { "id": { "type": "string" } } },
                "Thing": {
                    "allOf": [{ "$ref": "#/components/schemas/Base" }],
                    "minLength": 3
                }
            }),
        );
        let (_temp, ir, sink) = parse_value(&document);
        assert!(!sink.has_errors(), "{:?}", sink.as_slice());
        assert!(matches!(
            schema_named(&ir, "Thing"),
            SchemaNode::AllOf { branches, meta }
                if meta.docs.constraints == ["minLength: 3".to_owned()]
                    && meta.string_constraints().min_length.is_none()
                    && branches
                        .last()
                        .is_some_and(|typed| typed.meta().string_constraints().min_length == Some(3))
        ));
    }

    #[test]
    fn tuple_piece_coexists_and_lowers() {
        // A prefixItems tuple beside another piece lowers via the tuple path; prefixItems is the
        // 3.1-only trigger for the typed piece.
        let document = schemas_doc(
            "3.1.0",
            json!({
                "Base": { "type": "object", "properties": { "id": { "type": "string" } } },
                "Thing": {
                    "allOf": [{ "$ref": "#/components/schemas/Base" }],
                    "prefixItems": [{ "type": "string" }]
                }
            }),
        );
        let (_temp, ir, sink) = parse_value(&document);
        assert!(!sink.has_errors(), "{:?}", sink.as_slice());
        assert!(matches!(
            schema_named(&ir, "Thing"),
            SchemaNode::AllOf { branches, .. }
                if branches.len() == 2
                    && matches!(branches[0], SchemaNode::Ref { .. })
                    && matches!(branches[1], SchemaNode::Tuple { .. })
        ));
    }

    #[test]
    fn detects_supported_and_rejects_other_versions() {
        for (version, expected) in [
            ("3.0.3", OasVersion::V3_0),
            ("3.1.0", OasVersion::V3_1),
            ("3.2.0", OasVersion::V3_2),
            ("3.2.1", OasVersion::V3_2),
            ("3.2.10", OasVersion::V3_2),
        ] {
            assert_eq!(detect_version(version), Some(expected), "{version}");
        }
        for version in [
            "2.0",
            "3.3.0",
            "4.0.0",
            "3.2",
            "3.2.",
            "3.2.0-rc1",
            "3.2.x",
            "3.2.0.1",
            "",
        ] {
            assert_eq!(detect_version(version), None, "{version}");
        }
    }

    #[test]
    fn parses_the_entry_under_the_line_the_loader_read() {
        for (version, expected) in [
            ("3.0.3", OasVersion::V3_0),
            ("3.1.0", OasVersion::V3_1),
            ("3.2.0", OasVersion::V3_2),
        ] {
            let (_temp, ir, sink) = parse_value(&json!({ "openapi": version }));
            assert_eq!(ir.version, expected, "{version}");
            assert!(sink.as_slice().is_empty(), "{:?}", sink.as_slice());
        }
    }

    #[test]
    fn reports_an_entry_without_a_supported_version() {
        for (document, message) in [
            (
                json!({ "openapi": "3.3.0" }),
                "unsupported OpenAPI version '3.3.0'; expected 3.0.x, 3.1.x or 3.2.x",
            ),
            (
                json!({ "openapi": "2.0" }),
                "unsupported OpenAPI version '2.0'; expected 3.0.x, 3.1.x or 3.2.x",
            ),
            (
                json!({ "openapi": 3.1 }),
                "entry document is missing a string 'openapi' field",
            ),
            (
                json!({}),
                "entry document is missing a string 'openapi' field",
            ),
        ] {
            let (_temp, graph) = graph_for(&document);
            let mut sink = DiagnosticSink::new();
            assert!(parse(&graph, &mut sink).is_none(), "{document}");
            let reported = sink
                .as_slice()
                .iter()
                .map(|diagnostic| {
                    (
                        diagnostic.code,
                        diagnostic.severity,
                        diagnostic.message.as_str(),
                        diagnostic.json_pointer.as_deref(),
                    )
                })
                .collect::<Vec<_>>();
            assert_eq!(
                reported,
                [("OASTS2101", Severity::Error, message, Some("/openapi"))],
                "{document}"
            );
        }
    }

    #[test]
    fn official_fixtures_parse_without_input_errors() {
        for name in [
            "petstore-3.0",
            "tictactoe-3.1",
            "petstore-3.2",
            "rules-3.2",
            "methods-3.2",
            "params-3.2",
            "security-3.2",
            "streaming-3.2",
            "document-3.2",
            "encoding-3.2",
            "multipart-stream-3.2",
            "showcase-3.2",
            "scalar-parts-3.0",
            "scalar-parts-3.1",
            "scalar-parts-3.2",
            "petstore-2.0",
            "petstore-equivalence-2.0",
            "swagger2-showcase-2.0",
            "petstore-separate-2.0",
        ] {
            let (_config, graph) = load_fixture(name);
            let mut sink = DiagnosticSink::new();
            let ir = parse(&graph, &mut sink).expect("supported fixture");
            assert!(!ir.schemas.is_empty());
            assert!(!ir.operations.is_empty());
            assert!(!sink.has_errors(), "{name}: {:?}", sink.as_slice());
        }
    }

    #[test]
    fn preserves_schema_and_response_source_order() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/ordered": {
                    "get": {
                        "responses": {
                            "404": { "description": "missing" },
                            "200": { "description": "ok" },
                            "default": { "description": "fallback" }
                        }
                    }
                }
            },
            "components": {
                "schemas": {
                    "Zebra": { "type": "string" },
                    "Alpha": { "type": "string" }
                }
            }
        });
        let (_temp, graph) = graph_for(&document);
        let mut sink = DiagnosticSink::new();
        let ir = parse(&graph, &mut sink).expect("IR");
        assert_eq!(
            ir.schemas
                .iter()
                .map(|schema| schema.name.as_str())
                .collect::<Vec<_>>(),
            ["Zebra", "Alpha"]
        );
        assert_eq!(
            ir.operations[0]
                .responses
                .iter()
                .map(|response| response.status.clone())
                .collect::<Vec<_>>(),
            [
                ResponseStatus::Exact("404".to_owned()),
                ResponseStatus::Exact("200".to_owned()),
                ResponseStatus::Default,
            ]
        );
    }

    #[test]
    fn drops_reserved_header_parameters_before_path_operation_merging() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/headers": {
                    "parameters": [
                        { "name": "Content-TYPE", "in": "header", "schema": { "type": "string" } },
                        { "name": "keep-path", "in": "header", "schema": { "type": "string" } }
                    ],
                    "get": {
                        "parameters": [
                            { "name": "authorization", "in": "header", "schema": { "type": "string" } },
                            { "name": "AcCePt", "in": "header", "schema": { "type": "string" } },
                            { "name": "keep-operation", "in": "header", "schema": { "type": "string" } }
                        ],
                        "responses": { "204": { "description": "empty" } }
                    }
                }
            }
        });
        let (_temp, ir, sink) = parse_value(&document);

        assert_eq!(
            ir.operations[0]
                .parameters
                .iter()
                .map(|parameter| parameter.name.as_str())
                .collect::<Vec<_>>(),
            ["keep-path", "keep-operation"]
        );
        let diagnostics = sink
            .as_slice()
            .iter()
            .filter(|diagnostic| diagnostic.code == "OASTS2113")
            .collect::<Vec<_>>();
        assert_eq!(diagnostics.len(), 3);
        assert!(
            diagnostics
                .iter()
                .all(|diagnostic| diagnostic.severity == Severity::Warning)
        );
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.json_pointer.as_deref() == Some("/paths/~1headers/parameters/0")
        }));
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.json_pointer.as_deref() == Some("/paths/~1headers/get/parameters/0")
        }));
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.json_pointer.as_deref() == Some("/paths/~1headers/get/parameters/1")
        }));
        assert!(!sink.has_errors());
    }

    #[test]
    fn keeps_fetch_forbidden_header_parameters_in_the_ir() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/headers": {
                    "parameters": [
                        { "name": "Cookie", "in": "header", "schema": { "type": "string" } },
                        { "name": "Host", "in": "header", "required": true, "schema": { "type": "string" } },
                        { "name": "Accept", "in": "header", "schema": { "type": "string" } },
                        { "name": "Cookie", "in": "cookie", "required": true, "schema": { "type": "string" } }
                    ],
                    "get": {
                        "parameters": [
                            { "name": "cookie", "in": "header", "required": true, "schema": { "type": "string" } },
                            { "name": "X-Safe", "in": "header", "schema": { "type": "string" } }
                        ],
                        "responses": { "204": { "description": "empty" } }
                    }
                }
            }
        });
        let (_temp, ir, sink) = parse_value(&document);

        assert_eq!(
            ir.operations[0]
                .parameters
                .iter()
                .map(|parameter| (parameter.name.as_str(), parameter.location))
                .collect::<Vec<_>>(),
            [
                ("Cookie", ParamLocation::Header),
                ("Host", ParamLocation::Header),
                ("Cookie", ParamLocation::Cookie),
                ("cookie", ParamLocation::Header),
                ("X-Safe", ParamLocation::Header)
            ]
        );
        assert!(
            sink.as_slice()
                .iter()
                .all(|diagnostic| diagnostic.code != "OASTS5001")
        );
        assert_eq!(
            sink.as_slice()
                .iter()
                .filter(|diagnostic| diagnostic.code == "OASTS2113")
                .count(),
            1
        );
        assert!(!sink.has_errors());
    }

    #[test]
    fn canonicalizes_valid_media_keys_with_parameters_and_rejects_malformed_keys() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/media": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "Application/JSON": { "schema": { "type": "string" } },
                                "TEXT/*": { "schema": { "type": "string" } },
                                "*/*": { "schema": { "type": "string" } },
                                "application/json; charset=utf-8": { "schema": { "type": "string" } },
                                "*/json": { "schema": { "type": "string" } },
                                "missing-slash": { "schema": { "type": "string" } }
                            }
                        },
                        "responses": {
                            "200": {
                                "description": "ok",
                                "content": {
                                    "IMAGE/PNG": { "schema": { "type": "string" } },
                                    "image/png;quality=high": { "schema": { "type": "string" } },
                                    "image/(png)": { "schema": { "type": "string" } }
                                }
                            }
                        }
                    }
                }
            }
        });
        let (_temp, ir, sink) = parse_value(&document);
        let operation = &ir.operations[0];
        let request_media = &operation
            .request_body
            .as_ref()
            .expect("request body")
            .media_types;
        assert_eq!(
            request_media
                .iter()
                .map(|media| {
                    (
                        media.essence.as_str(),
                        media.full.as_str(),
                        media.raw_name.as_str(),
                    )
                })
                .collect::<Vec<_>>(),
            [
                ("application/json", "application/json", "Application/JSON"),
                ("text/*", "text/*", "TEXT/*"),
                ("*/*", "*/*", "*/*"),
                (
                    "application/json",
                    "application/json;charset=utf-8",
                    "application/json; charset=utf-8"
                ),
            ]
        );
        assert_eq!(
            operation.responses[0]
                .media_types
                .iter()
                .map(|media| {
                    (
                        media.essence.as_str(),
                        media.full.as_str(),
                        media.raw_name.as_str(),
                    )
                })
                .collect::<Vec<_>>(),
            [
                ("image/png", "image/png", "IMAGE/PNG"),
                (
                    "image/png",
                    "image/png;quality=high",
                    "image/png;quality=high"
                ),
            ]
        );

        let invalid = sink
            .as_slice()
            .iter()
            .filter(|diagnostic| diagnostic.code == "OASTS2111")
            .collect::<Vec<_>>();
        assert_eq!(invalid.len(), 3);
        assert!(
            invalid
                .iter()
                .all(|diagnostic| diagnostic.severity == Severity::Warning),
            "malformed content keys are unusable branches and are dropped"
        );
        assert!(
            invalid
                .iter()
                .all(|diagnostic| diagnostic.message.contains("malformed"))
        );
        assert!(invalid.iter().all(|diagnostic| {
            diagnostic.source_id.is_some() && diagnostic.json_pointer.is_some()
        }));
        assert!(
            sink.as_slice()
                .iter()
                .all(|diagnostic| diagnostic.code != CODE_DUPLICATE_MEDIA_TYPE)
        );
    }

    #[test]
    fn parameterized_content_key_preserves_quoted_value_in_canonical_full_name() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/watch": {
                    "get": {
                        "responses": {
                            "200": {
                                "description": "ok",
                                "content": {
                                    "Application/JSON; stream=watch; Note=\"a;b\"": { "schema": { "type": "string" } }
                                }
                            }
                        }
                    }
                }
            }
        });
        let (_temp, ir, sink) = parse_value(&document);

        let media = &ir.operations[0].responses[0].media_types[0];
        assert_eq!(media.essence, "application/json");
        assert_eq!(media.full, "application/json;note=\"a;b\";stream=watch");
        assert!(sink.as_slice().is_empty(), "{:#?}", sink.as_slice());
    }

    #[test]
    fn malformed_content_key_warns_and_drops_the_entry_without_erroring() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/watch": {
                    "get": {
                        "responses": {
                            "200": {
                                "description": "ok",
                                "content": {
                                    "string": { "schema": { "type": "string" } }
                                }
                            }
                        }
                    }
                }
            }
        });
        let (_temp, ir, sink) = parse_value(&document);

        // The unusable content key is dropped, leaving the no-content branch.
        assert!(ir.operations[0].responses[0].media_types.is_empty());

        let warnings = sink
            .as_slice()
            .iter()
            .filter(|diagnostic| diagnostic.code == "OASTS2111")
            .collect::<Vec<_>>();
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].severity, Severity::Warning);
        assert!(warnings[0].message.contains("malformed"));
        assert!(!sink.has_errors());
    }

    #[test]
    fn parameterized_media_ranges_warn_and_drop_while_bare_ranges_survive() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/ranges": {
                    "get": {
                        "responses": {
                            "200": {
                                "description": "ok",
                                "content": {
                                    "text/*": { "schema": { "type": "string" } },
                                    "text/*; q=0.5": { "schema": { "type": "string" } },
                                    "*/*": { "schema": { "type": "string" } }
                                }
                            }
                        }
                    }
                }
            }
        });
        let (_temp, ir, sink) = parse_value(&document);

        // The bare ranges keep their branches; the parameterized range is dropped.
        let essences = ir.operations[0].responses[0]
            .media_types
            .iter()
            .map(|media| media.essence.as_str())
            .collect::<Vec<_>>();
        assert_eq!(essences, ["text/*", "*/*"]);

        let warnings = sink
            .as_slice()
            .iter()
            .filter(|diagnostic| diagnostic.code == "OASTS2111")
            .collect::<Vec<_>>();
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].severity, Severity::Warning);
        assert!(warnings[0].message.contains("text/*; q=0.5"));
        assert!(!sink.has_errors());
    }

    #[test]
    fn duplicate_canonical_media_keys_diagnose_the_second_and_drop_both() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/duplicate": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "Application/JSON; Charset=utf-8; version=1": { "schema": { "type": "string" } },
                                "application/json;VERSION=1;charset=utf-8": { "schema": { "type": "integer" } },
                                "text/plain": { "schema": { "type": "string" } }
                            }
                        },
                        "responses": {
                            "200": {
                                "description": "ok",
                                "content": {
                                    "TEXT/*": { "schema": { "type": "string" } },
                                    "text/*": { "schema": { "type": "integer" } },
                                    "image/*": { "schema": { "type": "string" } }
                                }
                            }
                        }
                    }
                }
            }
        });
        let (_temp, ir, sink) = parse_value(&document);
        let operation = &ir.operations[0];
        assert_eq!(
            operation
                .request_body
                .as_ref()
                .expect("request body")
                .media_types[0]
                .essence,
            "text/plain"
        );
        assert_eq!(operation.responses[0].media_types[0].essence, "image/*");

        let duplicates = sink
            .as_slice()
            .iter()
            .filter(|diagnostic| diagnostic.code == "OASTS2112")
            .collect::<Vec<_>>();
        assert_eq!(duplicates.len(), 2);
        assert!(
            duplicates
                .iter()
                .all(|diagnostic| diagnostic.severity == Severity::Error)
        );
        assert!(duplicates.iter().any(|diagnostic| {
            diagnostic.json_pointer.as_deref()
                == Some("/paths/~1duplicate/post/requestBody/content/application~1json;VERSION=1;charset=utf-8")
                && diagnostic
                    .message
                    .contains("Application/JSON; Charset=utf-8; version=1")
                && diagnostic
                    .message
                    .contains("application/json;VERSION=1;charset=utf-8")
                && diagnostic
                    .message
                    .contains("application/json;charset=utf-8;version=1")
        }));
        assert!(duplicates.iter().any(|diagnostic| {
            diagnostic.json_pointer.as_deref()
                == Some("/paths/~1duplicate/post/responses/200/content/text~1*")
                && diagnostic.message.contains("TEXT/*")
                && diagnostic.message.contains("text/*")
        }));
        assert!(sink.has_errors());
    }

    #[test]
    fn content_keys_with_empty_parameter_slots_canonicalize_as_if_absent() {
        // RFC 9110 §5.6.6 lets a `;` slot hold no parameter, so these keys are well formed and `text/plain;` names the same media as `text/plain`.
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/slots": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "application/json; ;charset=UTF-8;": { "schema": { "type": "string" } }
                            }
                        },
                        "responses": {
                            "200": {
                                "description": "ok",
                                "content": {
                                    "text/plain": { "schema": { "type": "string" } },
                                    "text/plain;": { "schema": { "type": "string" } },
                                    "image/*;": { "schema": { "type": "string" } }
                                }
                            }
                        }
                    }
                }
            }
        });
        let (_temp, ir, sink) = parse_value(&document);
        let operation = &ir.operations[0];
        let body = operation.request_body.as_ref().expect("request body");
        assert_eq!(body.media_types.len(), 1);
        assert_eq!(body.media_types[0].full, "application/json;charset=utf-8");
        let responses = &operation.responses[0].media_types;
        assert_eq!(responses.len(), 1);
        assert_eq!(responses[0].full, "image/*");
        let codes = sink
            .as_slice()
            .iter()
            .map(|diagnostic| (diagnostic.code, diagnostic.severity))
            .collect::<Vec<_>>();
        assert_eq!(codes, [(CODE_DUPLICATE_MEDIA_TYPE, Severity::Error)]);
    }

    #[test]
    fn parses_streaming_media_type_extension_only_from_boolean_true() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/streaming": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "application/marked": {
                                    "x-oasts-streaming": true,
                                    "schema": { "type": "string" }
                                },
                                "application/unmarked": {
                                    "x-oasts-streaming": false,
                                    "schema": { "type": "string" }
                                },
                                "application/non-boolean": {
                                    "x-oasts-streaming": "true",
                                    "schema": { "type": "string" }
                                },
                                "application/absent": {
                                    "schema": { "type": "string" }
                                }
                            }
                        },
                        "responses": { "204": { "description": "empty" } }
                    }
                }
            }
        });
        let (_temp, ir, sink) = parse_value(&document);
        let media_types = &ir.operations[0]
            .request_body
            .as_ref()
            .expect("request body")
            .media_types;

        assert!(media_types[0].streaming_marked);
        assert!(!media_types[1].streaming_marked);
        assert!(!media_types[2].streaming_marked);
        assert!(!media_types[3].streaming_marked);
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
    }

    #[test]
    fn preserves_client_media_and_schema_facts_needed_after_parsing() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/facts": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "multipart/form-data": {
                                    "schema": {
                                        "type": "object",
                                        "properties": {
                                            "encoded": {
                                                "type": "string",
                                                "contentEncoding": "8bit"
                                            }
                                        }
                                    },
                                    "encoding": {
                                        "encoded": { "allowReserved": false }
                                    }
                                }
                            }
                        },
                        "responses": {
                            "200": {
                                "description": "schema optional",
                                "content": { "text/plain": {} }
                            }
                        }
                    }
                }
            }
        });
        let (_temp, ir, sink) = parse_value(&document);
        let operation = &ir.operations[0];
        let request_media = &operation
            .request_body
            .as_ref()
            .expect("request body")
            .media_types[0];
        let first_property_content_encoding = |schema: &SchemaNode| match schema {
            SchemaNode::Object { properties, .. } => {
                properties[0].1.meta().content_encoding.clone()
            }
            _ => None,
        };
        assert_eq!(
            first_property_content_encoding(&request_media.schema),
            Some("8bit".to_owned())
        );
        assert_eq!(
            first_property_content_encoding(&operation.responses[0].media_types[0].schema),
            None
        );
        assert!(request_media.encodings[0].1.allow_reserved_explicit);
        assert!(request_media.schema_present);
        assert!(!operation.responses[0].media_types[0].schema_present);
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
    }

    #[test]
    fn parses_all_parameter_serialization_styles_without_applying_defaults() {
        let styles = [
            "form",
            "simple",
            "label",
            "matrix",
            "spaceDelimited",
            "pipeDelimited",
            "deepObject",
            "invalid",
        ];
        let parameters = styles
            .iter()
            .enumerate()
            .map(|(index, style)| {
                json!({
                    "name": format!("parameter-{index}"),
                    "in": "query",
                    "style": style,
                    "explode": index == 0,
                    "allowReserved": index == 0,
                    "schema": { "type": "string" }
                })
            })
            .chain([json!({
                "name": "defaults",
                "in": "query",
                "schema": { "type": "string" }
            })])
            .collect::<Vec<_>>();
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/styles": {
                    "get": {
                        "parameters": parameters,
                        "responses": { "204": { "description": "empty" } }
                    }
                }
            }
        });
        let (_temp, ir, sink) = parse_value(&document);
        let parameters = &ir.operations[0].parameters;
        assert_eq!(
            parameters
                .iter()
                .take(8)
                .map(|parameter| parameter.style)
                .collect::<Vec<_>>(),
            [
                Some(ParamStyle::Form),
                Some(ParamStyle::Simple),
                Some(ParamStyle::Label),
                Some(ParamStyle::Matrix),
                Some(ParamStyle::SpaceDelimited),
                Some(ParamStyle::PipeDelimited),
                Some(ParamStyle::DeepObject),
                None,
            ]
        );
        assert_eq!(parameters[0].explode, Some(true));
        assert!(parameters[0].allow_reserved);
        assert_eq!(parameters[1].explode, Some(false));
        assert!(!parameters[1].allow_reserved);
        assert_eq!(parameters[8].explode, None);
        assert!(!parameters[8].allow_reserved);
        assert!(
            parameters
                .iter()
                .all(|parameter| parameter.content_media_type.is_none())
        );
        assert!(sink.as_slice().iter().any(|diagnostic| {
            diagnostic.code == CODE_SHAPE
                && diagnostic.json_pointer.as_deref()
                    == Some("/paths/~1styles/get/parameters/7/style")
                && diagnostic.message.contains("parameter.style")
        }));
    }

    fn document_with_parameter(parameter: Value) -> Value {
        json!({
            "openapi": "3.1.0",
            "paths": {
                "/parameter": {
                    "get": {
                        "parameters": [parameter],
                        "responses": { "204": { "description": "empty" } }
                    }
                }
            }
        })
    }

    #[test]
    fn parameter_content_parses_schema_and_ignores_serialization_fields() {
        let document = document_with_parameter(json!({
            "name": "filter",
            "in": "query",
            "content": {
                "Application/JSON": { "schema": { "type": "integer" } }
            },
            "style": "invalid",
            "explode": true,
            "allowReserved": true
        }));
        let (_temp, ir, sink) = parse_value(&document);
        let parameter = &ir.operations[0].parameters[0];

        assert_eq!(
            parameter.content_media_type.as_deref(),
            Some("application/json")
        );
        assert!(matches!(
            parameter.schema,
            SchemaNode::Primitive {
                ty: PrimitiveType::Integer,
                ..
            }
        ));
        assert_eq!(parameter.style, None);
        assert_eq!(parameter.explode, None);
        assert!(!parameter.allow_reserved);
        assert!(sink.as_slice().is_empty(), "{:#?}", sink.as_slice());
    }

    #[test]
    fn parameter_content_with_two_entries_is_a_shape_error() {
        let document = document_with_parameter(json!({
            "name": "filter",
            "in": "query",
            "content": {
                "application/json": { "schema": { "type": "integer" } },
                "text/plain": { "schema": { "type": "string" } }
            }
        }));
        let (_temp, _ir, sink) = parse_value(&document);

        assert!(sink.as_slice().iter().any(|diagnostic| {
            diagnostic.code == CODE_SHAPE
                && diagnostic.message == "parameter content map must contain exactly one entry"
        }));
        assert!(sink.has_errors());
    }

    #[test]
    fn parameter_without_schema_or_content_keeps_unsupported_warning() {
        for parameter in [
            json!({ "name": "filter", "in": "query" }),
            json!({ "name": "filter", "in": "query", "content": {} }),
        ] {
            let document = document_with_parameter(parameter);
            let (_temp, ir, sink) = parse_value(&document);
            let parameter = &ir.operations[0].parameters[0];

            assert_eq!(parameter.content_media_type, None);
            assert!(matches!(parameter.schema, SchemaNode::Unknown { .. }));
            assert!(sink.as_slice().iter().any(|diagnostic| {
                diagnostic.code == CODE_UNSUPPORTED
                    && diagnostic.json_pointer.as_deref()
                        == Some("/paths/~1parameter/get/parameters/0/schema")
            }));
        }
    }

    #[test]
    fn malformed_parameter_content_shape_or_key_is_diagnosed_and_dropped() {
        for (content, code) in [
            (json!([]), CODE_SHAPE),
            (
                json!({ "missing-slash": { "schema": { "type": "string" } } }),
                CODE_MEDIA_TYPE,
            ),
        ] {
            let document = document_with_parameter(json!({
                "name": "filter",
                "in": "query",
                "content": content
            }));
            let (_temp, ir, sink) = parse_value(&document);

            assert!(ir.operations[0].parameters.is_empty());
            assert!(
                sink.as_slice()
                    .iter()
                    .any(|diagnostic| diagnostic.code == code)
            );
            assert!(
                sink.as_slice()
                    .iter()
                    .all(|diagnostic| { diagnostic.code != CODE_UNSUPPORTED })
            );
        }
    }

    #[test]
    fn parses_applicable_request_encoding_objects_and_resolves_headers() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/encoding": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "APPLICATION/X-WWW-FORM-URLENCODED": {
                                    "schema": { "type": "object" },
                                    "encoding": {
                                        "field-a": {
                                            "contentType": "application/json; note=\"a,b\", text/plain, application/xml",
                                            "headers": {
                                                "X-Required": { "$ref": "#/components/headers/Required" },
                                                "X-Optional": { "schema": { "type": "integer" } }
                                            },
                                            "style": "deepObject",
                                            "explode": true,
                                            "allowReserved": true
                                        },
                                        "field-b": {}
                                    }
                                },
                                "MULTIPART/FORM-DATA": {
                                    "schema": { "type": "object" },
                                    "encoding": { "upload": { "style": "form" } }
                                },
                                "application/json": {
                                    "schema": { "type": "object" },
                                    "encoding": { "ignored": { "style": "simple" } }
                                }
                            }
                        },
                        "responses": {
                            "200": {
                                "description": "ok",
                                "content": {
                                    "multipart/mixed": {
                                        "schema": { "type": "object" },
                                        "encoding": { "ignored-response": { "style": "form" } }
                                    }
                                }
                            }
                        }
                    }
                }
            },
            "components": {
                "headers": {
                    "Required": { "required": true, "schema": { "type": "string" } }
                }
            }
        });
        let (_temp, ir, sink) = parse_value(&document);
        let media_types = &ir.operations[0]
            .request_body
            .as_ref()
            .expect("request body")
            .media_types;
        let form = media_types
            .iter()
            .find(|media| media.essence == "application/x-www-form-urlencoded")
            .expect("form media type");
        assert_eq!(
            form.encodings
                .iter()
                .map(|(name, _)| name.as_str())
                .collect::<Vec<_>>(),
            ["field-a", "field-b"]
        );
        let encoding = &form.encodings[0].1;
        assert_eq!(
            encoding.content_type,
            Some(vec![
                "application/json; note=\"a,b\"".to_owned(),
                "text/plain".to_owned(),
                "application/xml".to_owned(),
            ])
        );
        assert_eq!(encoding.style, Some(ParamStyle::DeepObject));
        assert_eq!(encoding.explode, Some(true));
        assert!(encoding.allow_reserved);
        assert_eq!(
            encoding
                .headers
                .iter()
                .map(|(name, header)| (name.as_str(), header.required))
                .collect::<Vec<_>>(),
            [("X-Required", true), ("X-Optional", false)]
        );
        assert_eq!(
            encoding.headers[0].1.source.json_pointer,
            "/components/headers/Required"
        );
        assert!(
            encoding
                .headers
                .iter()
                .all(|(_, header)| header.content_media_type.is_none())
        );
        assert!(matches!(
            encoding.headers[0].1.schema,
            SchemaNode::Primitive {
                ty: PrimitiveType::String,
                ..
            }
        ));
        assert_eq!(form.encodings[1].1.content_type, None);
        assert_eq!(form.encodings[1].1.explode, None);
        assert!(!form.encodings[1].1.allow_reserved);

        let multipart = media_types
            .iter()
            .find(|media| media.essence == "multipart/form-data")
            .expect("multipart media type");
        assert_eq!(multipart.encodings[0].1.style, Some(ParamStyle::Form));
        assert!(
            media_types
                .iter()
                .find(|media| media.essence == "application/json")
                .expect("JSON media type")
                .encodings
                .is_empty()
        );
        assert!(
            ir.operations[0].responses[0].media_types[0]
                .encodings
                .is_empty()
        );
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
    }

    fn document_with_encoding_header(header: Value) -> Value {
        json!({
            "openapi": "3.1.0",
            "paths": {
                "/encoding-header": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "multipart/form-data": {
                                    "schema": { "type": "object" },
                                    "encoding": {
                                        "field": { "headers": { "X-Field": header } }
                                    }
                                }
                            }
                        },
                        "responses": { "204": { "description": "empty" } }
                    }
                }
            }
        })
    }

    #[test]
    fn encoding_header_content_parses_schema_without_unsupported_warning() {
        let document = document_with_encoding_header(json!({
            "content": {
                "Application/JSON; Charset=UTF-8": {
                    "schema": { "type": "boolean" }
                }
            }
        }));
        let (_temp, ir, sink) = parse_value(&document);
        let header = &ir.operations[0]
            .request_body
            .as_ref()
            .expect("request body")
            .media_types[0]
            .encodings[0]
            .1
            .headers[0]
            .1;

        assert_eq!(
            header.content_media_type.as_deref(),
            Some("application/json;charset=utf-8")
        );
        assert!(matches!(
            header.schema,
            SchemaNode::Primitive {
                ty: PrimitiveType::Boolean,
                ..
            }
        ));
        assert!(sink.as_slice().is_empty(), "{:#?}", sink.as_slice());
    }

    #[test]
    fn encoding_header_content_with_two_entries_is_a_shape_error() {
        let document = document_with_encoding_header(json!({
            "content": {
                "application/json": { "schema": { "type": "boolean" } },
                "text/plain": { "schema": { "type": "string" } }
            }
        }));
        let (_temp, _ir, sink) = parse_value(&document);

        assert!(sink.as_slice().iter().any(|diagnostic| {
            diagnostic.code == CODE_SHAPE
                && diagnostic.message
                    == "encoding header content map must contain exactly one entry"
        }));
        assert!(sink.has_errors());
    }

    #[test]
    fn encoding_header_without_schema_or_content_keeps_unsupported_warning() {
        for value in [json!({}), json!({ "content": {} })] {
            let document = document_with_encoding_header(value);
            let (_temp, ir, sink) = parse_value(&document);
            let header = &ir.operations[0]
                .request_body
                .as_ref()
                .expect("request body")
                .media_types[0]
                .encodings[0]
                .1
                .headers[0]
                .1;

            assert_eq!(header.content_media_type, None);
            assert!(matches!(header.schema, SchemaNode::Unknown { .. }));
            assert!(sink.as_slice().iter().any(|diagnostic| {
                diagnostic.code == CODE_UNSUPPORTED
                    && diagnostic.json_pointer.as_deref()
                        == Some(
                            "/paths/~1encoding-header/post/requestBody/content/multipart~1form-data/encoding/field/headers/X-Field/schema"
                        )
            }));
        }
    }

    fn document_with_response(response: Value) -> Value {
        json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/response": {
                    "get": { "responses": { "200": response } }
                }
            },
            "components": {
                "headers": {
                    "Referenced": {
                        "required": true,
                        "deprecated": true,
                        "description": "referenced header",
                        "schema": { "type": "boolean" }
                    }
                }
            }
        })
    }

    #[test]
    fn response_headers_parse_required_optional_and_ref() {
        let document = document_with_response(json!({
            "description": "ok",
            "headers": {
                "X-Required": {
                    "required": true,
                    "description": "required header",
                    "schema": { "type": "string" }
                },
                "x-optional": { "schema": { "type": "integer" } },
                "X-Referenced": { "$ref": "#/components/headers/Referenced" }
            }
        }));
        let (_temp, ir, sink) = parse_value(&document);
        let headers = &ir.operations[0].responses[0].headers;

        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        assert_eq!(
            headers
                .iter()
                .map(|(name, header)| {
                    (
                        name.as_str(),
                        header.required,
                        header.deprecated,
                        header.description.as_deref(),
                    )
                })
                .collect::<Vec<_>>(),
            [
                ("X-Required", true, false, Some("required header")),
                ("x-optional", false, false, None),
                ("X-Referenced", true, true, Some("referenced header")),
            ]
        );
        assert!(matches!(
            headers[0].1.schema,
            SchemaNode::Primitive {
                ty: PrimitiveType::String,
                ..
            }
        ));
        assert!(matches!(
            headers[1].1.schema,
            SchemaNode::Primitive {
                ty: PrimitiveType::Integer,
                ..
            }
        ));
        assert!(matches!(
            headers[2].1.schema,
            SchemaNode::Primitive {
                ty: PrimitiveType::Boolean,
                ..
            }
        ));
        assert_eq!(
            headers[2].1.source.json_pointer,
            "/components/headers/Referenced"
        );
        assert!(
            headers
                .iter()
                .all(|(_, header)| header.content_media_type.is_none())
        );
    }

    #[test]
    fn response_header_content_parses_schema_without_unsupported_warning() {
        let document = document_with_response(json!({
            "description": "ok",
            "headers": {
                "X-Content": {
                    "content": {
                        "Application/JSON; Charset=UTF-8": {
                            "schema": { "type": "string" }
                        }
                    }
                }
            }
        }));
        let (_temp, ir, sink) = parse_value(&document);
        let header = &ir.operations[0].responses[0].headers[0].1;

        assert_eq!(
            header.content_media_type.as_deref(),
            Some("application/json;charset=utf-8")
        );
        assert!(matches!(
            header.schema,
            SchemaNode::Primitive {
                ty: PrimitiveType::String,
                ..
            }
        ));
        assert!(sink.as_slice().is_empty(), "{:#?}", sink.as_slice());
    }

    #[test]
    fn response_header_content_with_two_entries_is_a_shape_error() {
        let document = document_with_response(json!({
            "description": "ok",
            "headers": {
                "X-Content": {
                    "content": {
                        "application/json": { "schema": { "type": "string" } },
                        "text/plain": { "schema": { "type": "string" } }
                    }
                }
            }
        }));
        let (_temp, _ir, sink) = parse_value(&document);

        assert!(sink.as_slice().iter().any(|diagnostic| {
            diagnostic.code == CODE_SHAPE
                && diagnostic.message
                    == "response header content map must contain exactly one entry"
        }));
        assert!(sink.has_errors());
    }

    #[test]
    fn response_header_without_schema_or_content_keeps_unsupported_warning() {
        for value in [json!({}), json!({ "content": {} })] {
            let document = document_with_response(json!({
                "description": "ok",
                "headers": { "X-Missing": value }
            }));
            let (_temp, ir, sink) = parse_value(&document);
            let diagnostic = sink
                .as_slice()
                .iter()
                .find(|diagnostic| diagnostic.code == CODE_UNSUPPORTED)
                .expect("unsupported schema warning");

            assert_eq!(diagnostic.severity, Severity::Warning);
            assert_eq!(
                diagnostic.json_pointer.as_deref(),
                Some("/paths/~1response/get/responses/200/headers/X-Missing/schema")
            );
            assert!(ir.operations[0].responses[0].headers.is_empty());
        }
    }

    #[test]
    fn response_header_content_type_dropped_with_warning() {
        let document = document_with_response(json!({
            "description": "ok",
            "headers": {
                "content-TYPE": { "schema": { "type": "string" } }
            }
        }));
        let (_temp, ir, sink) = parse_value(&document);
        let diagnostic = sink
            .as_slice()
            .iter()
            .find(|diagnostic| diagnostic.code == CODE_HEADER_CONTENT_TYPE)
            .expect("Content-Type warning");

        assert_eq!(diagnostic.severity, Severity::Warning);
        assert_eq!(
            diagnostic.json_pointer.as_deref(),
            Some("/paths/~1response/get/responses/200/headers/content-TYPE")
        );
        assert!(ir.operations[0].responses[0].headers.is_empty());
    }

    #[test]
    fn response_header_case_duplicate_is_error() {
        let document = document_with_response(json!({
            "description": "ok",
            "headers": {
                "X-Rate-Limit": { "schema": { "type": "integer" } },
                "x-rate-limit": { "schema": { "type": "string" } }
            }
        }));
        let (_temp, ir, sink) = parse_value(&document);
        let diagnostic = sink
            .as_slice()
            .iter()
            .find(|diagnostic| diagnostic.code == CODE_HEADER_DUPLICATE)
            .expect("duplicate header error");

        assert_eq!(diagnostic.severity, Severity::Error);
        assert_eq!(
            diagnostic.json_pointer.as_deref(),
            Some("/paths/~1response/get/responses/200/headers/x-rate-limit")
        );
        assert_eq!(
            diagnostic.message,
            "response header 'x-rate-limit' conflicts case-insensitively with 'X-Rate-Limit'"
        );
        assert_eq!(ir.operations[0].responses[0].headers.len(), 1);
        assert_eq!(ir.operations[0].responses[0].headers[0].0, "X-Rate-Limit");
    }

    #[test]
    fn links_parse_operation_id_and_ref_forms() {
        let document = document_with_response(json!({
            "description": "ok",
            "links": {
                "ById": {
                    "operationId": "getThing",
                    "parameters": {
                        "id": "{$request.body#/id}",
                        "limit": 10
                    },
                    "description": "lookup"
                },
                "ByRef": { "operationRef": "#/paths/~1things~1{id}/get" }
            }
        }));
        let (_temp, ir, sink) = parse_value(&document);
        let links = &ir.operations[0].responses[0].links;

        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].name, "ById");
        assert_eq!(
            links[0].target,
            LinkTarget::OperationId("getThing".to_owned())
        );
        assert_eq!(
            links[0].parameters,
            [
                ("id".to_owned(), "{$request.body#/id}".to_owned()),
                ("limit".to_owned(), "10".to_owned()),
            ]
        );
        assert_eq!(links[0].description.as_deref(), Some("lookup"));
        assert_eq!(
            links[1].target,
            LinkTarget::OperationRef("#/paths/~1things~1{id}/get".to_owned())
        );
        assert!(links[1].parameters.is_empty());
    }

    #[test]
    fn link_with_both_targets_is_error() {
        let document = document_with_response(json!({
            "description": "ok",
            "links": {
                "Ambiguous": { "operationId": "getThing", "operationRef": "#/paths/~1things/get" }
            }
        }));
        let (_temp, ir, sink) = parse_value(&document);
        let diagnostic = sink
            .as_slice()
            .iter()
            .find(|diagnostic| diagnostic.code == CODE_LINK_TARGET)
            .expect("link target error");

        assert_eq!(diagnostic.severity, Severity::Error);
        assert_eq!(
            diagnostic.json_pointer.as_deref(),
            Some("/paths/~1response/get/responses/200/links/Ambiguous")
        );
        assert_eq!(
            diagnostic.message,
            "link 'Ambiguous' declares both operationId and operationRef"
        );
        assert!(ir.operations[0].responses[0].links.is_empty());
    }

    #[test]
    fn link_with_neither_target_is_error() {
        let document = document_with_response(json!({
            "description": "ok",
            "links": { "Missing": { "description": "no target" } }
        }));
        let (_temp, ir, sink) = parse_value(&document);
        let diagnostic = sink
            .as_slice()
            .iter()
            .find(|diagnostic| diagnostic.code == CODE_LINK_TARGET)
            .expect("link target error");

        assert_eq!(diagnostic.severity, Severity::Error);
        assert_eq!(
            diagnostic.json_pointer.as_deref(),
            Some("/paths/~1response/get/responses/200/links/Missing")
        );
        assert_eq!(
            diagnostic.message,
            "link 'Missing' declares neither operationId nor operationRef"
        );
        assert!(ir.operations[0].responses[0].links.is_empty());
    }

    #[test]
    fn malformed_response_header_and_link_shapes_are_diagnosed_and_dropped() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/response": {
                    "get": {
                        "responses": {
                            "200": { "description": "bad headers map", "headers": [] },
                            "201": {
                                "description": "bad header entries",
                                "headers": {
                                    "Scalar": 7,
                                    "ResolvedScalar": { "$ref": "#/components/headers/Scalar" }
                                }
                            },
                            "202": { "description": "bad links map", "links": [] },
                            "203": {
                                "description": "bad link entry",
                                "links": { "Scalar": 7 }
                            }
                        }
                    }
                }
            },
            "components": { "headers": { "Scalar": 7 } }
        });
        let (_temp, ir, sink) = parse_value(&document);
        let diagnostics = sink
            .as_slice()
            .iter()
            .filter(|diagnostic| diagnostic.code == CODE_SHAPE)
            .collect::<Vec<_>>();

        assert_eq!(diagnostics.len(), 4, "{:#?}", sink.as_slice());
        assert!(
            diagnostics
                .iter()
                .all(|diagnostic| diagnostic.severity == Severity::Error)
        );
        assert_eq!(
            diagnostics
                .iter()
                .filter_map(|diagnostic| diagnostic.json_pointer.as_deref())
                .collect::<Vec<_>>(),
            [
                "/paths/~1response/get/responses/200/headers",
                "/paths/~1response/get/responses/201/headers/Scalar",
                "/paths/~1response/get/responses/202/links",
                "/paths/~1response/get/responses/203/links/Scalar",
            ]
        );
        assert!(
            ir.operations
                .iter()
                .flat_map(|operation| &operation.responses)
                .all(|response| response.headers.is_empty() && response.links.is_empty())
        );
    }

    #[test]
    fn response_header_external_ref_materializes() {
        let temp = TempDir::new().expect("temp directory");
        let config = json!({
            "schemaVersion": 1,
            "input": { "path": "openapi.json" },
            "output": "generated"
        });
        let document = document_with_response(json!({
            "description": "ok",
            "headers": {
                "X-External": { "schema": { "$ref": "schemas.json#/HeaderValue" } }
            }
        }));
        std::fs::write(
            temp.path().join("oasts.json"),
            serde_json::to_vec(&config).expect("config json"),
        )
        .expect("write config");
        std::fs::write(
            temp.path().join("openapi.json"),
            serde_json::to_vec(&document).expect("document json"),
        )
        .expect("write document");
        std::fs::write(
            temp.path().join("schemas.json"),
            br#"{"HeaderValue":{"type":"string"}}"#,
        )
        .expect("write external schema");
        let resolved =
            load_single(Some(Path::new("oasts.json")), temp.path()).expect("resolved config");
        let mut load_sink = DiagnosticSink::new();
        let graph =
            load_graph(&resolved, &mut InputRecorder::off(), &mut load_sink).expect("graph");
        assert!(!load_sink.has_errors(), "{:#?}", load_sink.as_slice());
        let mut sink = DiagnosticSink::new();
        let ir = parse(&graph, &mut sink).expect("IR");

        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        assert!(matches!(
            ir.operations[0].responses[0].headers[0].1.schema,
            SchemaNode::Ref { .. }
        ));
        let materialized = ir
            .schemas
            .iter()
            .find(|schema| schema.name == "HeaderValue")
            .expect("external header schema materialized");
        assert!(matches!(
            materialized.schema,
            SchemaNode::Primitive {
                ty: PrimitiveType::String,
                ..
            }
        ));
    }

    #[test]
    fn synthesizes_default_root_server_when_servers_are_absent_or_empty() {
        for document in [
            json!({ "openapi": "3.1.0" }),
            json!({ "openapi": "3.1.0", "servers": [] }),
        ] {
            let (_temp, ir, sink) = parse_value(&document);

            assert_eq!(ir.root_servers.len(), 1);
            assert_eq!(ir.root_servers[0].url, "/");
            assert!(ir.root_servers[0].variables.is_empty());
            assert_eq!(ir.root_servers[0].source.json_pointer, "");
            assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        }
    }

    #[test]
    fn parses_root_servers_and_operation_over_path_server_inheritance() {
        let document = json!({
            "openapi": "3.1.0",
            "servers": [
                {
                    "url": "https://{region}.example.test/{version}",
                    "variables": {
                        "region": { "default": "us", "enum": ["us", "eu"] },
                        "version": { "default": "v1" }
                    }
                }
            ],
            "paths": {
                "/inherited": {
                    "servers": [{ "url": "https://path.example.test" }],
                    "get": { "responses": { "204": { "description": "empty" } } },
                    "post": {
                        "servers": [],
                        "responses": { "204": { "description": "empty" } }
                    },
                    "put": {
                        "servers": [{ "url": "https://operation.example.test" }],
                        "responses": { "204": { "description": "empty" } }
                    }
                },
                "/root-fallback-later": {
                    "get": { "responses": { "204": { "description": "empty" } } }
                }
            }
        });
        let (_temp, ir, sink) = parse_value(&document);
        assert_eq!(
            ir.root_servers[0].url,
            "https://{region}.example.test/{version}"
        );
        assert_eq!(
            ir.root_servers[0]
                .variables
                .iter()
                .map(|(name, variable)| (name.as_str(), variable.default.as_str()))
                .collect::<Vec<_>>(),
            [("region", "us"), ("version", "v1")]
        );
        assert_eq!(ir.root_servers[0].variables[0].1.enum_values, ["us", "eu"]);
        let operation = |method: &str| {
            ir.operations
                .iter()
                .find(|operation| operation.method == method)
                .expect("operation")
        };
        assert_eq!(operation("get").servers[0].url, "https://path.example.test");
        assert!(operation("post").servers.is_empty());
        assert_eq!(
            operation("put").servers[0].url,
            "https://operation.example.test"
        );
        let root_fallback = ir
            .operations
            .iter()
            .find(|operation| {
                operation.method == "get"
                    && operation
                        .source
                        .json_pointer
                        .contains("root-fallback-later")
            })
            .expect("root fallback operation");
        assert!(root_fallback.servers.is_empty());
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
    }

    #[test]
    fn server_variable_empty_enum_errors_from_31() {
        for version in ["3.1.0", "3.2.0"] {
            let document = json!({
                "openapi": version,
                "servers": [{
                    "url": "https://{region}.example.test",
                    "variables": { "region": { "default": "us", "enum": [] } }
                }]
            });
            let (_temp, ir, sink) = parse_value(&document);
            let diagnostic = sink
                .as_slice()
                .iter()
                .find(|diagnostic| diagnostic.code == CODE_SERVER_VAR_ENUM_EMPTY)
                .expect("empty enum diagnostic");
            assert_eq!(diagnostic.severity, Severity::Error, "{version}");
            assert_eq!(
                diagnostic.json_pointer.as_deref(),
                Some("/servers/0/variables/region/enum")
            );
            assert!(sink.has_errors());
            assert!(ir.root_servers[0].variables[0].1.enum_values.is_empty());
        }
    }

    #[test]
    fn server_variable_empty_enum_warns_in_30() {
        let document = json!({
            "openapi": "3.0.3",
            "servers": [{
                "url": "https://{region}.example.test",
                "variables": { "region": { "default": "us", "enum": [] } }
            }]
        });
        let (_temp, _ir, sink) = parse_value(&document);
        let diagnostic = sink
            .as_slice()
            .iter()
            .find(|diagnostic| diagnostic.code == CODE_SERVER_VAR_ENUM_EMPTY)
            .expect("empty enum diagnostic");
        assert_eq!(diagnostic.severity, Severity::Warning);
        assert_eq!(
            diagnostic.json_pointer.as_deref(),
            Some("/servers/0/variables/region/enum")
        );
        assert!(!sink.has_errors());
    }

    #[test]
    fn server_variable_default_not_in_enum_errors_from_31() {
        for version in ["3.1.0", "3.2.0"] {
            let document = json!({
                "openapi": version,
                "servers": [{
                    "url": "https://{region}.example.test",
                    "variables": { "region": { "default": "ap", "enum": ["us", "eu"] } }
                }]
            });
            let (_temp, _ir, sink) = parse_value(&document);
            let diagnostic = sink
                .as_slice()
                .iter()
                .find(|diagnostic| diagnostic.code == CODE_SERVER_VAR_DEFAULT)
                .expect("default membership diagnostic");
            assert_eq!(diagnostic.severity, Severity::Error, "{version}");
            assert_eq!(
                diagnostic.json_pointer.as_deref(),
                Some("/servers/0/variables/region/default")
            );
            assert!(sink.has_errors());
        }
    }

    #[test]
    fn server_variable_default_not_in_enum_warns_in_30() {
        let document = json!({
            "openapi": "3.0.3",
            "servers": [{
                "url": "https://{region}.example.test",
                "variables": { "region": { "default": "ap", "enum": ["us", "eu"] } }
            }]
        });
        let (_temp, _ir, sink) = parse_value(&document);
        let diagnostic = sink
            .as_slice()
            .iter()
            .find(|diagnostic| diagnostic.code == CODE_SERVER_VAR_DEFAULT)
            .expect("default membership diagnostic");
        assert_eq!(diagnostic.severity, Severity::Warning);
        assert_eq!(
            diagnostic.json_pointer.as_deref(),
            Some("/servers/0/variables/region/default")
        );
        assert!(!sink.has_errors());
    }

    #[test]
    fn server_variable_valid_enum_and_default_clean() {
        let document = json!({
            "openapi": "3.1.0",
            "servers": [{
                "url": "https://{region}.example.test/{version}",
                "variables": {
                    "region": { "default": "us", "enum": ["us", "eu"] },
                    "version": { "default": "v1" }
                }
            }]
        });
        let (_temp, ir, sink) = parse_value(&document);
        assert_eq!(sink.as_slice(), []);
        assert_eq!(ir.root_servers[0].variables.len(), 2);
        assert_eq!(ir.root_servers[0].variables[0].1.default, "us");
        assert_eq!(ir.root_servers[0].variables[0].1.enum_values, ["us", "eu"]);
        assert_eq!(ir.root_servers[0].variables[1].1.default, "v1");
        assert!(ir.root_servers[0].variables[1].1.enum_values.is_empty());
    }

    #[test]
    fn parses_security_requirements_and_every_security_scheme_kind() {
        let document = json!({
            "openapi": "3.1.0",
            "security": [
                { "oauth": ["read", "write"], "queryKey": [] },
                {}
            ],
            "x-http": { "type": "http", "scheme": "digest" },
            "paths": {
                "/security": {
                    "get": { "responses": { "204": { "description": "empty" } } },
                    "post": {
                        "security": [],
                        "responses": { "204": { "description": "empty" } }
                    },
                    "put": {
                        "security": [{ "mutual": [] }, {}],
                        "responses": { "204": { "description": "empty" } }
                    }
                }
            },
            "components": {
                "securitySchemes": {
                    "http": { "type": "http", "scheme": "bearer" },
                    "httpDefault": { "type": "http" },
                    "queryKey": { "type": "apiKey", "in": "query", "name": "key" },
                    "headerKey": { "type": "apiKey", "in": "header", "name": "X-Key" },
                    "cookieKey": { "type": "apiKey", "in": "cookie", "name": "session" },
                    "badKey": { "type": "apiKey", "in": "path", "name": "bad" },
                    "oauth": { "type": "oauth2" },
                    "openid": { "type": "openIdConnect" },
                    "mutual": { "type": "mutualTLS" },
                    "other": { "type": "custom" },
                    "referenced": { "$ref": "#/x-http" }
                }
            }
        });
        let (_temp, ir, sink) = parse_value(&document);
        assert_eq!(
            ir.root_security,
            vec![
                vec![
                    (
                        "oauth".to_owned(),
                        vec!["read".to_owned(), "write".to_owned()]
                    ),
                    ("queryKey".to_owned(), Vec::new())
                ],
                Vec::new()
            ]
        );
        let operation = |method: &str| {
            ir.operations
                .iter()
                .find(|operation| operation.method == method)
                .expect("operation")
        };
        assert_eq!(operation("get").security, None);
        assert_eq!(operation("post").security, Some(Vec::new()));
        assert_eq!(
            operation("put").security,
            Some(vec![vec![("mutual".to_owned(), Vec::new())], Vec::new()])
        );
        assert_eq!(
            ir.security_schemes
                .iter()
                .map(|scheme| scheme.name.as_str())
                .collect::<Vec<_>>(),
            [
                "http",
                "httpDefault",
                "queryKey",
                "headerKey",
                "cookieKey",
                "badKey",
                "oauth",
                "openid",
                "mutual",
                "other",
                "referenced"
            ]
        );
        assert_eq!(
            ir.security_schemes
                .iter()
                .map(|scheme| scheme.kind.clone())
                .collect::<Vec<_>>(),
            [
                SecKind::Http {
                    scheme: "bearer".to_owned(),
                    bearer_format: None
                },
                SecKind::Http {
                    scheme: String::new(),
                    bearer_format: None
                },
                SecKind::ApiKey {
                    location: ParamLocation::Query,
                    name: "key".to_owned()
                },
                SecKind::ApiKey {
                    location: ParamLocation::Header,
                    name: "X-Key".to_owned()
                },
                SecKind::ApiKey {
                    location: ParamLocation::Cookie,
                    name: "session".to_owned()
                },
                SecKind::Other,
                SecKind::OAuth2 {
                    flows: OAuthFlows {
                        declared: false,
                        implicit: None,
                        password: None,
                        client_credentials: None,
                        authorization_code: None,
                        device_authorization: None
                    },
                    metadata_url: None
                },
                SecKind::OpenIdConnect { url: String::new() },
                SecKind::MutualTls,
                SecKind::Other,
                SecKind::Http {
                    scheme: "digest".to_owned(),
                    bearer_format: None
                }
            ]
        );
        assert_eq!(ir.security_schemes[10].source.json_pointer, "/x-http");
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
    }

    #[test]
    fn oauth2_flows_parse_all_four_types_and_scope_order() {
        let document = json!({
            "openapi": "3.1.0",
            "components": { "securitySchemes": {
                "oauth": {
                    "type": "oauth2",
                    "flows": {
                        "implicit": {
                            "authorizationUrl": " https://example.test/authorize?raw=%2F ",
                            "refreshUrl": "refresh:implicit",
                            "scopes": { "read": "Read access", "shared": "Shared access" }
                        },
                        "password": {
                            "tokenUrl": " token:password ",
                            "scopes": { "write": "Write access", "shared": "Repeated" }
                        },
                        "clientCredentials": {
                            "tokenUrl": "token:client",
                            "refreshUrl": "refresh:client",
                            "scopes": { "admin": "Admin access" }
                        },
                        "authorizationCode": {
                            "authorizationUrl": "authorize:code",
                            "tokenUrl": "token:code",
                            "refreshUrl": "refresh:code",
                            "scopes": { "final": "Final access" }
                        }
                    }
                }
            }}
        });
        let (_temp, ir, sink) = parse_value(&document);
        let flows = OAuthFlows {
            declared: true,
            implicit: Some(OAuthFlow {
                authorization_url: Some(" https://example.test/authorize?raw=%2F ".to_owned()),
                device_authorization_url: None,
                token_url: None,
                refresh_url: Some("refresh:implicit".to_owned()),
                scopes: vec![
                    ("read".to_owned(), "Read access".to_owned()),
                    ("shared".to_owned(), "Shared access".to_owned()),
                ],
            }),
            password: Some(OAuthFlow {
                authorization_url: None,
                device_authorization_url: None,
                token_url: Some(" token:password ".to_owned()),
                refresh_url: None,
                scopes: vec![
                    ("write".to_owned(), "Write access".to_owned()),
                    ("shared".to_owned(), "Repeated".to_owned()),
                ],
            }),
            client_credentials: Some(OAuthFlow {
                authorization_url: None,
                device_authorization_url: None,
                token_url: Some("token:client".to_owned()),
                refresh_url: Some("refresh:client".to_owned()),
                scopes: vec![("admin".to_owned(), "Admin access".to_owned())],
            }),
            authorization_code: Some(OAuthFlow {
                authorization_url: Some("authorize:code".to_owned()),
                device_authorization_url: None,
                token_url: Some("token:code".to_owned()),
                refresh_url: Some("refresh:code".to_owned()),
                scopes: vec![("final".to_owned(), "Final access".to_owned())],
            }),
            device_authorization: None,
        };
        assert_eq!(
            ir.security_schemes[0].kind,
            SecKind::OAuth2 {
                flows: flows.clone(),
                metadata_url: None
            }
        );
        let implicit = flows.implicit.as_ref().expect("implicit flow");
        assert_eq!(
            implicit.authorization_url.as_deref(),
            Some(" https://example.test/authorize?raw=%2F ")
        );
        assert_eq!(implicit.token_url, None);
        assert_eq!(implicit.refresh_url.as_deref(), Some("refresh:implicit"));
        assert_eq!(
            implicit.scopes,
            [
                ("read".to_owned(), "Read access".to_owned()),
                ("shared".to_owned(), "Shared access".to_owned())
            ]
        );
        let password = flows.password.as_ref().expect("password flow");
        assert_eq!(password.token_url.as_deref(), Some(" token:password "));
        assert_eq!(
            password.scopes,
            [
                ("write".to_owned(), "Write access".to_owned()),
                ("shared".to_owned(), "Repeated".to_owned())
            ]
        );
        let client = flows
            .client_credentials
            .as_ref()
            .expect("client credentials flow");
        assert_eq!(client.token_url.as_deref(), Some("token:client"));
        assert_eq!(client.refresh_url.as_deref(), Some("refresh:client"));
        assert_eq!(
            client.scopes,
            [("admin".to_owned(), "Admin access".to_owned())]
        );
        let code = flows
            .authorization_code
            .as_ref()
            .expect("authorization code flow");
        assert_eq!(code.authorization_url.as_deref(), Some("authorize:code"));
        assert_eq!(code.token_url.as_deref(), Some("token:code"));
        assert_eq!(code.refresh_url.as_deref(), Some("refresh:code"));
        assert_eq!(
            code.scopes,
            [("final".to_owned(), "Final access".to_owned())]
        );
        assert_eq!(
            flows.declared_scopes(),
            ["read", "shared", "write", "admin", "final"]
        );
        assert!(!flows.is_empty());
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
    }

    #[test]
    fn http_bearer_format_parses_verbatim() {
        let document = json!({
            "openapi": "3.1.0",
            "components": { "securitySchemes": {
                "formatted": { "type": "http", "scheme": "bearer", "bearerFormat": " JWT + custom " },
                "plain": { "type": "http", "scheme": "basic" }
            }}
        });
        let (_temp, ir, sink) = parse_value(&document);
        assert!(matches!(
            &ir.security_schemes[0].kind,
            SecKind::Http { scheme, bearer_format }
                if scheme == "bearer" && bearer_format.as_deref() == Some(" JWT + custom ")
        ));
        assert!(matches!(
            &ir.security_schemes[1].kind,
            SecKind::Http { scheme, bearer_format }
                if scheme == "basic" && bearer_format.is_none()
        ));
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
    }

    #[test]
    fn openidconnect_url_parses_verbatim() {
        let document = json!({
            "openapi": "3.1.0",
            "components": { "securitySchemes": {
                "present": { "type": "openIdConnect", "openIdConnectUrl": " oidc://raw value " },
                "missing": { "type": "openIdConnect" }
            }}
        });
        let (_temp, ir, sink) = parse_value(&document);
        assert_eq!(
            ir.security_schemes[0].kind,
            SecKind::OpenIdConnect {
                url: " oidc://raw value ".to_owned()
            }
        );
        assert_eq!(
            ir.security_schemes[1].kind,
            SecKind::OpenIdConnect { url: String::new() }
        );
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
    }

    #[test]
    fn oauth2_missing_flows_yields_empty_flows() {
        let document = json!({
            "openapi": "3.1.0",
            "components": { "securitySchemes": {
                "oauth": { "type": "oauth2" },
                "flowWithoutScopes": {
                    "type": "oauth2",
                    "flows": { "password": { "tokenUrl": "token:password", "scopes": {} } }
                }
            } }
        });
        let (_temp, ir, sink) = parse_value(&document);
        assert_eq!(
            ir.security_schemes[0].kind,
            SecKind::OAuth2 {
                flows: OAuthFlows {
                    declared: false,
                    implicit: None,
                    password: None,
                    client_credentials: None,
                    authorization_code: None,
                    device_authorization: None
                },
                metadata_url: None
            }
        );
        assert!(matches!(
            &ir.security_schemes[1].kind,
            SecKind::OAuth2 { flows, .. }
                if flows.password.as_ref().is_some_and(|flow| flow.scopes.is_empty())
        ));
        assert!(sink.as_slice().is_empty());
    }

    #[test]
    fn flow_without_scopes_map_errors_1438() {
        let document = json!({
            "openapi": "3.1.0",
            "components": { "securitySchemes": { "oauth": {
                "type": "oauth2",
                "flows": {
                    "password": { "tokenUrl": "https://example.test/token" }
                }
            } } }
        });
        let (_temp, _ir, sink) = parse_value(&document);
        let diagnostic = sink
            .as_slice()
            .iter()
            .find(|diagnostic| diagnostic.code == CODE_SECURITY_FLOWS_SHAPE)
            .expect("missing scopes diagnostic");
        assert_eq!(diagnostic.severity, Severity::Error);
        assert_eq!(
            diagnostic.json_pointer.as_deref(),
            Some("/components/securitySchemes/oauth/flows/password")
        );
        assert_eq!(diagnostic.message, "OAuth2 flow requires a scopes map");
    }

    #[test]
    fn oauth2_flows_skip_specification_extensions() {
        let document = json!({
            "openapi": "3.1.1",
            "components": { "securitySchemes": { "oauth": {
                "type": "oauth2",
                "flows": {
                    "x-vendor-note": "internal",
                    "implicit": {
                        "authorizationUrl": "https://example.test/authorize",
                        "scopes": {}
                    }
                }
            } } }
        });
        let (_temp, ir, sink) = parse_value(&document);
        assert!(matches!(
            &ir.security_schemes[0].kind,
            SecKind::OAuth2 { flows, .. } if flows.implicit.is_some()
        ));
        assert!(sink.as_slice().is_empty());
    }

    #[test]
    fn unrecognized_flow_key_is_error_oasts1438() {
        let document = json!({
            "openapi": "3.1.0",
            "components": { "securitySchemes": { "oauth": {
                "type": "oauth2",
                "flows": { "deviceCode": { "scopes": {} } }
            } } }
        });
        let (_temp, _ir, sink) = parse_value(&document);
        let diagnostic = sink
            .as_slice()
            .iter()
            .find(|diagnostic| diagnostic.code == CODE_SECURITY_FLOWS_SHAPE)
            .expect("flow shape diagnostic");
        assert_eq!(diagnostic.severity, Severity::Error);
        assert_eq!(
            diagnostic.json_pointer.as_deref(),
            Some("/components/securitySchemes/oauth/flows/deviceCode")
        );
        assert_eq!(diagnostic.message, "unrecognized OAuth2 flow 'deviceCode'");
    }

    #[test]
    fn non_string_scope_value_is_error_oasts1438() {
        let document = json!({
            "openapi": "3.1.0",
            "components": { "securitySchemes": { "oauth": {
                "type": "oauth2",
                "flows": { "implicit": {
                    "authorizationUrl": "https://example.test/authorize",
                    "scopes": { "read": "Read access", "write": 7 }
                } }
            } } }
        });
        let (_temp, ir, sink) = parse_value(&document);
        let diagnostic = sink
            .as_slice()
            .iter()
            .find(|diagnostic| diagnostic.code == CODE_SECURITY_FLOWS_SHAPE)
            .expect("scope shape diagnostic");
        assert_eq!(diagnostic.severity, Severity::Error);
        assert_eq!(
            diagnostic.json_pointer.as_deref(),
            Some("/components/securitySchemes/oauth/flows/implicit/scopes")
        );
        assert_eq!(
            diagnostic.message,
            "OAuth2 scopes must map scope names to description strings"
        );
        assert_eq!(
            ir.security_schemes[0].kind,
            SecKind::OAuth2 {
                flows: OAuthFlows {
                    declared: true,
                    implicit: Some(OAuthFlow {
                        authorization_url: Some("https://example.test/authorize".to_owned()),
                        device_authorization_url: None,
                        token_url: None,
                        refresh_url: None,
                        scopes: Vec::new()
                    }),
                    password: None,
                    client_credentials: None,
                    authorization_code: None,
                    device_authorization: None
                },
                metadata_url: None
            }
        );
    }

    #[test]
    fn non_object_oauth2_shapes_use_general_shape_error() {
        let document = json!({
            "openapi": "3.1.0",
            "components": { "securitySchemes": {
                "badFlows": { "type": "oauth2", "flows": 7 },
                "badFlow": { "type": "oauth2", "flows": { "password": 7 } }
            } }
        });
        let (_temp, ir, sink) = parse_value(&document);
        assert!(matches!(
            &ir.security_schemes[0].kind,
            SecKind::OAuth2 { flows, .. } if flows.is_empty()
        ));
        assert!(matches!(
            &ir.security_schemes[1].kind,
            SecKind::OAuth2 { flows, .. } if flows.is_empty()
        ));
        assert_eq!(
            sink.as_slice()
                .iter()
                .filter(|diagnostic| diagnostic.code == CODE_SHAPE)
                .count(),
            2
        );
    }

    #[test]
    fn security_descriptor_bytes_unchanged_after_seckind_payload() {
        let temp = TempDir::new().expect("temp directory");
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "components": { "securitySchemes": {
                "oauth": {
                    "type": "oauth2",
                    "flows": {
                        "authorizationCode": {
                            "authorizationUrl": "https://example.test/authorize",
                            "tokenUrl": "https://example.test/token",
                            "scopes": { "read": "Read access" }
                        }
                    }
                },
                "http": { "type": "http", "scheme": "bearer", "bearerFormat": "JWT" },
                "oidc": { "type": "openIdConnect", "openIdConnectUrl": "https://example.test/.well-known/openid-configuration" }
            }},
            "paths": { "/secure": { "get": {
                "operationId": "secure",
                "security": [{ "oauth": ["read"] }, { "http": [] }, { "oidc": [] }],
                "responses": { "204": { "description": "ok" } }
            }}}
        });
        std::fs::write(
            temp.path().join("openapi.json"),
            serde_json::to_vec(&document).expect("OpenAPI JSON"),
        )
        .expect("write OpenAPI");
        let config = json!({
            "schemaVersion": 1,
            "input": { "path": "openapi.json" },
            "output": "generated",
            "artifacts": { "types": true, "client": true },
            "client": { "authEnforcement": "types", "baseUrl": { "source": "runtime" } },
            "validation": { "engine": "off", "unchecked": "allow" }
        });
        let config_path = temp.path().join("oasts.json");
        let resolved = load_single_from_json(
            &config_path,
            &serde_json::to_vec(&config).expect("config JSON"),
        )
        .expect("resolved config");
        let mut sink = DiagnosticSink::new();
        let files = compile_pipeline(
            &resolved,
            FetcherHandle::None,
            true,
            &mut InputRecorder::off(),
            &mut sink,
        )
        .expect("generated files");
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        let client = files
            .iter()
            .find(|file| file.relative_path == "client/operations/secure.ts")
            .expect("secure client operation");
        let start = client.content.find("  security:").expect("security start");
        let end = client.content[start..]
            .find("  responses:")
            .expect("responses start")
            + start;
        assert_eq!(
            &client.content[start..end],
            "  security: authAlternatives([\n    [{ name: \"oauth\", apply: bearerCredential, scopes: [\"read\"] }],\n    [{ name: \"http\", apply: bearerCredential, scopes: [] }],\n    [{ name: \"oidc\", apply: bearerCredential, scopes: [] }],\n  ]),\n"
        );
    }

    #[test]
    fn malformed_client_metadata_shapes_are_diagnosed_without_blocking_ir() {
        let document = json!({
            "openapi": "3.1.0",
            "servers": {},
            "security": {},
            "paths": {
                "/malformed": {
                    "servers": [
                        7,
                        {},
                        { "url": "https://variables-array.example.test", "variables": [] },
                        {
                            "url": "https://variables.example.test",
                            "variables": {
                                "scalar": 7,
                                "missing-default": {},
                                "enum-scalar": { "default": "x", "enum": "x" },
                                "enum-member": { "default": "x", "enum": ["x", 7] }
                            }
                        }
                    ],
                    "get": {
                        "parameters": [{
                            "name": "raw-booleans",
                            "in": "query",
                            "explode": "yes",
                            "allowReserved": "yes",
                            "schema": { "type": "string" }
                        }],
                        "security": [7, { "scalar-scopes": "read" }, { "mixed-scopes": ["read", 7] }],
                        "requestBody": {
                            "content": {
                                "application/x-www-form-urlencoded": {
                                    "schema": { "type": "object" },
                                    "encoding": []
                                },
                                "multipart/form-data": {
                                    "schema": { "type": "object" },
                                    "encoding": {
                                        "scalar": 7,
                                        "headers-array": { "headers": [] },
                                        "header-scalar": { "headers": { "X-Scalar": 7 } },
                                        "header-schema": { "headers": { "X-Missing": {} } },
                                        "style": { "style": "invalid" }
                                    }
                                }
                            }
                        },
                        "responses": { "204": { "description": "empty" } }
                    }
                }
            },
            "components": { "securitySchemes": [] }
        });
        let (_temp, ir, sink) = parse_value(&document);
        let operation = &ir.operations[0];

        assert!(ir.root_servers.is_empty());
        assert!(ir.root_security.is_empty());
        assert!(ir.security_schemes.is_empty());
        assert_eq!(operation.servers.len(), 2);
        assert_eq!(operation.servers[1].variables.len(), 2);
        assert!(operation.servers[1].variables[0].1.enum_values.is_empty());
        assert_eq!(operation.servers[1].variables[1].1.enum_values, ["x"]);
        assert_eq!(operation.parameters[0].explode, None);
        assert!(!operation.parameters[0].allow_reserved);
        assert_eq!(operation.security, Some(Vec::new()));
        let multipart = operation
            .request_body
            .as_ref()
            .expect("request body")
            .media_types
            .iter()
            .find(|media| media.essence == "multipart/form-data")
            .expect("multipart");
        assert_eq!(multipart.encodings.len(), 4);
        assert!(multipart.encodings[0].1.headers.is_empty());
        assert!(multipart.encodings[1].1.headers.is_empty());
        assert_eq!(multipart.encodings[2].1.headers.len(), 1);
        assert_eq!(multipart.encodings[3].1.style, None);
        assert!(sink.has_errors());
        assert!(sink.as_slice().iter().any(|diagnostic| {
            diagnostic.code == CODE_UNSUPPORTED && diagnostic.message.contains("encoding header")
        }));

        let scalar_scheme_document = json!({
            "openapi": "3.1.0",
            "components": { "securitySchemes": { "scalar": 7 } }
        });
        let (_temp, ir, sink) = parse_value(&scalar_scheme_document);
        assert!(ir.security_schemes.is_empty());
        assert!(sink.has_errors());
    }

    #[test]
    fn normalizes_nullable_forms_to_the_same_flag() {
        for (version, schema) in [
            ("3.0.3", json!({ "type": "string", "nullable": true })),
            ("3.1.0", json!({ "type": ["string", "null"] })),
        ] {
            let document = json!({
                "openapi": version,
                "components": { "schemas": { "Value": schema } }
            });
            let (_temp, graph) = graph_for(&document);
            let mut sink = DiagnosticSink::new();
            let ir = parse(&graph, &mut sink).expect("IR");
            assert!(ir.schemas[0].schema.is_nullable());
            assert!(matches!(
                ir.schemas[0].schema,
                SchemaNode::Primitive {
                    ty: PrimitiveType::String,
                    ..
                }
            ));
        }
    }

    #[test]
    fn primitive_metadata_carries_structured_numeric_constraints() {
        let document = json!({
            "openapi": "3.1.0",
            "components": {
                "schemas": {
                    "Bounded": {
                        "type": "number",
                        "minimum": 1,
                        "maximum": 9,
                        "exclusiveMinimum": 2,
                        "exclusiveMaximum": 8
                    }
                }
            }
        });
        let (_temp, ir, sink) = parse_value(&document);
        assert!(!sink.has_errors(), "{:?}", sink.as_slice());
        assert!(matches!(ir.schemas[0].schema, SchemaNode::Primitive { .. }));
        let meta = ir.schemas[0].schema.meta();

        assert_eq!(
            meta.numeric_constraints()
                .minimum
                .as_ref()
                .map(ToString::to_string),
            Some("1".to_owned())
        );
        assert_eq!(
            meta.numeric_constraints()
                .maximum
                .as_ref()
                .map(ToString::to_string),
            Some("9".to_owned())
        );
        assert_eq!(
            meta.numeric_constraints().exclusive_minimum,
            Some(crate::ir::ExclusiveBound::Number(serde_json::Number::from(
                2
            )))
        );
        assert_eq!(
            meta.numeric_constraints().exclusive_maximum,
            Some(crate::ir::ExclusiveBound::Number(serde_json::Number::from(
                8
            )))
        );
        assert!(meta.docs.constraints.contains(&"minimum: 1".to_owned()));
        assert!(
            meta.docs
                .constraints
                .contains(&"exclusiveMaximum: 8".to_owned())
        );

        let document = json!({
            "openapi": "3.0.3",
            "components": {
                "schemas": {
                    "Bounded": {
                        "type": "number",
                        "minimum": 1,
                        "exclusiveMinimum": true
                    }
                }
            }
        });
        let (_temp, ir, sink) = parse_value(&document);
        assert!(!sink.has_errors(), "{:?}", sink.as_slice());
        assert_eq!(
            ir.schemas[0]
                .schema
                .meta()
                .numeric_constraints()
                .exclusive_minimum,
            Some(crate::ir::ExclusiveBound::Boolean(true))
        );
    }

    #[test]
    fn schema_metadata_carries_structured_validation_constraints() {
        let document: Value = serde_json::from_str(
            r#"{
                "openapi": "3.1.0",
                "components": {
                    "schemas": {
                        "Constrained": {
                            "type": "object",
                            "minLength": 1,
                            "maxLength": 2,
                            "pattern": "^[a-z]+$",
                            "multipleOf": 1.2300,
                            "minItems": 3,
                            "maxItems": 4,
                            "uniqueItems": true,
                            "minProperties": 5,
                            "maxProperties": 6
                        }
                    }
                }
            }"#,
        )
        .expect("valid OpenAPI document");
        let (_temp, ir, sink) = parse_value(&document);
        assert!(!sink.has_errors(), "{:?}", sink.as_slice());
        let meta = ir.schemas[0].schema.meta();

        assert_eq!(meta.string_constraints().min_length, Some(1));
        assert_eq!(meta.string_constraints().max_length, Some(2));
        assert_eq!(
            meta.string_constraints().pattern.as_deref(),
            Some("^[a-z]+$")
        );
        assert_eq!(
            meta.numeric_constraints()
                .multiple_of
                .as_ref()
                .map(ToString::to_string),
            Some("1.2300".to_owned())
        );
        assert_eq!(meta.array_constraints().min_items, Some(3));
        assert_eq!(meta.array_constraints().max_items, Some(4));
        assert!(meta.array_constraints().unique_items);
        assert_eq!(meta.object_constraints().min_properties, Some(5));
        assert_eq!(meta.object_constraints().max_properties, Some(6));
    }

    fn assert_invalid_multiple_of(multiple_of: &str) {
        let document: Value = serde_json::from_str(&format!(
            r#"{{
                "openapi": "3.1.0",
                "components": {{
                    "schemas": {{
                        "Value": {{"type": "number", "multipleOf": {multiple_of}}}
                    }}
                }}
            }}"#
        ))
        .expect("valid OpenAPI document");
        let (_temp, ir, sink) = parse_value(&document);
        let diagnostics = sink
            .as_slice()
            .iter()
            .filter(|diagnostic| diagnostic.code == CODE_MULTIPLE_OF)
            .collect::<Vec<_>>();

        assert_eq!(diagnostics.len(), 1, "{:?}", sink.as_slice());
        assert_eq!(diagnostics[0].severity, Severity::Error);
        assert!(
            diagnostics[0]
                .json_pointer
                .as_deref()
                .is_some_and(|pointer| pointer.ends_with("/multipleOf"))
        );
        assert!(
            ir.schemas[0]
                .schema
                .meta()
                .numeric_constraints()
                .multiple_of
                .is_none()
        );
    }

    #[test]
    fn multipleof_zero_is_input_error() {
        assert_invalid_multiple_of("0");
    }

    #[test]
    fn multipleof_negative_is_input_error() {
        assert_invalid_multiple_of("-1");
    }

    #[test]
    fn multipleof_nonrepresentable_is_input_error() {
        assert_invalid_multiple_of("1e999");
    }

    #[test]
    fn invalid_multipleof_absent_from_constraint_docs() {
        let invalid = json!({
            "openapi": "3.1.0",
            "components": {
                "schemas": {
                    "Value": {"type": "number", "multipleOf": 0, "minimum": 1}
                }
            }
        });
        let (_temp, ir, sink) = parse_value(&invalid);
        let constraints = &ir.schemas[0].schema.meta().docs.constraints;
        assert!(sink.has_errors());
        assert!(constraints.contains(&"minimum: 1".to_owned()));
        assert!(
            !constraints
                .iter()
                .any(|entry| entry.starts_with("multipleOf:"))
        );

        let valid = json!({
            "openapi": "3.1.0",
            "components": {
                "schemas": {
                    "Value": {"type": "number", "multipleOf": 2}
                }
            }
        });
        let (_temp, ir, sink) = parse_value(&valid);
        assert!(!sink.has_errors(), "{:?}", sink.as_slice());
        assert!(
            ir.schemas[0]
                .schema
                .meta()
                .docs
                .constraints
                .contains(&"multipleOf: 2".to_owned())
        );
    }

    #[test]
    fn multiple_of_and_exclusive_bounds_follow_dialect_spelling() {
        for (version, multiple_of, exclusive_minimum) in [
            ("3.0.3", "2.500", json!(true)),
            ("3.1.0", "2.500", json!(1.25)),
        ] {
            let document: Value = serde_json::from_str(&format!(
                r#"{{
                    "openapi": "{version}",
                    "components": {{
                        "schemas": {{
                            "Constrained": {{
                                "type": "number",
                                "exclusiveMinimum": {exclusive_minimum},
                                "multipleOf": {multiple_of}
                            }}
                        }}
                    }}
                }}"#
            ))
            .expect("valid OpenAPI document");
            let (_temp, ir, sink) = parse_value(&document);
            assert!(!sink.has_errors(), "{:?}", sink.as_slice());
            let numeric = ir.schemas[0].schema.meta().numeric_constraints();

            assert_eq!(
                numeric.multiple_of.as_ref().map(ToString::to_string),
                Some(multiple_of.to_owned())
            );
            if version == "3.0.3" {
                assert_eq!(
                    numeric.exclusive_minimum,
                    Some(crate::ir::ExclusiveBound::Boolean(true))
                );
            } else {
                assert_eq!(version, "3.1.0");
                assert_eq!(
                    numeric.exclusive_minimum,
                    Some(crate::ir::ExclusiveBound::Number(
                        "1.25".parse().expect("number")
                    ))
                );
            }
        }
    }

    #[test]
    fn dependent_required_preserves_document_order() {
        let document: Value = serde_json::from_str(
            r#"{
                "openapi": "3.1.0",
                "components": {
                    "schemas": {
                        "Address": {
                            "type": "object",
                            "dependentRequired": {
                                "billing_address": ["credit_card", "name"],
                                "shipping_address": ["name"]
                            }
                        }
                    }
                }
            }"#,
        )
        .expect("valid OpenAPI document");
        let (_temp, ir, sink) = parse_value(&document);
        assert!(!sink.has_errors(), "{:?}", sink.as_slice());

        assert!(
            matches!(
                &ir.schemas[0].schema,
                SchemaNode::Object { dependent_required, .. }
                    if *dependent_required
                        == vec![
                            (
                                "billing_address".to_owned(),
                                vec!["credit_card".to_owned(), "name".to_owned()]
                            ),
                            ("shipping_address".to_owned(), vec!["name".to_owned()]),
                        ]
            ),
            "dependentRequired schema should retain its object shape and document order"
        );
    }

    #[test]
    fn new_validation_applicators_are_retained_without_validator_rejections() {
        let document: Value = serde_json::from_str(
            r#"{
                "openapi": "3.1.0",
                "components": {
                    "schemas": {
                        "Rejected": {
                            "propertyNames": {},
                            "if": {},
                            "maxContains": 2,
                            "dependentSchemas": {},
                            "then": {},
                            "patternProperties": {},
                            "contains": {},
                            "else": {},
                            "minContains": 1,
                            "unevaluatedItems": false,
                            "not": { "type": "string" },
                            "unevaluatedProperties": false
                        }
                    }
                }
            }"#,
        )
        .expect("valid OpenAPI document");
        let (_temp, ir, sink) = parse_value(&document);
        assert!(!sink.has_errors(), "{:?}", sink.as_slice());
        assert!(matches!(ir.schemas[0].schema, SchemaNode::Any { .. }));
        assert!(
            ir.schemas[0]
                .schema
                .meta()
                .rejected_validation_keywords
                .is_empty()
        );
        let applicators = ir.schemas[0].schema.meta().validation_applicators();
        assert!(applicators.not.is_some());
        assert!(applicators.property_names.is_some());
        assert!(applicators.pattern_properties.is_empty());
        assert!(applicators.contains.is_some());
        assert!(applicators.dependent_schemas.is_empty());
        assert!(applicators.conditional.is_some());
        assert!(applicators.unevaluated_items.is_some());
        assert!(applicators.unevaluated_properties.is_some());
    }

    #[test]
    fn structural_validation_constraints_default_for_absent_and_malformed_values() {
        let document = json!({
            "openapi": "3.1.0",
            "components": {
                "schemas": {
                    "Absent": { "type": "object" },
                    "Malformed": {
                        "type": "object",
                        "minLength": "one",
                        "maxLength": -1,
                        "pattern": 7,
                        "multipleOf": "two",
                        "minItems": "three",
                        "maxItems": -4,
                        "uniqueItems": "yes",
                        "minProperties": "five",
                        "maxProperties": -6,
                        "dependentRequired": []
                    }
                }
            }
        });
        let (_temp, ir, sink) = parse_value(&document);
        let diagnostics = sink
            .as_slice()
            .iter()
            .filter(|diagnostic| diagnostic.code == CODE_MULTIPLE_OF)
            .collect::<Vec<_>>();
        assert_eq!(diagnostics.len(), 1, "{:?}", sink.as_slice());
        assert_eq!(diagnostics[0].severity, Severity::Error);

        for schema in &ir.schemas {
            let meta = schema.schema.meta();
            assert_eq!(meta.string_constraints().min_length, None);
            assert_eq!(meta.string_constraints().max_length, None);
            assert_eq!(meta.string_constraints().pattern, None);
            assert_eq!(meta.numeric_constraints().multiple_of, None);
            assert_eq!(meta.array_constraints().min_items, None);
            assert_eq!(meta.array_constraints().max_items, None);
            assert!(!meta.array_constraints().unique_items);
            assert_eq!(meta.object_constraints().min_properties, None);
            assert_eq!(meta.object_constraints().max_properties, None);
            assert!(meta.rejected_validation_keywords.is_empty());
            assert!(
                matches!(
                    &schema.schema,
                    SchemaNode::Object { dependent_required, .. } if dependent_required.is_empty()
                ),
                "test schemas should retain their object shape with empty dependentRequired"
            );
        }
    }

    #[test]
    fn multiple_of_retains_positive_and_rejects_nonpositive_divisors() {
        // Both dialects share the numeric collection and input-diagnostic paths.
        for version in ["3.0.3", "3.1.0"] {
            for (literal, expected) in [("0", None), ("-2", None), ("2.5", Some("2.5"))] {
                let document: Value = serde_json::from_str(&format!(
                    r#"{{
                        "openapi": "{version}",
                        "components": {{
                            "schemas": {{
                                "N": {{ "type": "number", "multipleOf": {literal} }}
                            }}
                        }}
                    }}"#
                ))
                .expect("valid OpenAPI document");
                let (_temp, ir, sink) = parse_value(&document);
                let diagnostics = sink
                    .as_slice()
                    .iter()
                    .filter(|diagnostic| diagnostic.code == CODE_MULTIPLE_OF)
                    .collect::<Vec<_>>();
                assert_eq!(diagnostics.len(), usize::from(expected.is_none()));
                assert_eq!(
                    ir.schemas[0]
                        .schema
                        .meta()
                        .numeric_constraints()
                        .multiple_of
                        .as_ref()
                        .map(ToString::to_string),
                    expected.map(str::to_owned),
                    "{version} multipleOf {literal}"
                );
            }
        }
    }

    #[test]
    fn conditional_keeps_the_type_approximation_diagnostic_and_validator_ir() {
        let document = json!({
            "openapi": "3.1.0",
            "components": { "schemas": { "Conditional": { "if": { "type": "string" } } } }
        });
        let (_temp, graph) = graph_for(&document);
        let mut sink = DiagnosticSink::new();
        let ir = parse(&graph, &mut sink).expect("IR");
        assert!(!sink.has_errors());
        assert!(!sink.as_slice().is_empty());
        assert!(matches!(ir.schemas[0].schema, SchemaNode::Any { .. }));
        assert!(
            ir.schemas[0]
                .schema
                .meta()
                .validation_applicators()
                .conditional
                .is_some()
        );
    }

    #[test]
    fn not_preserves_object_siblings_and_its_validator_subschema() {
        let document = schemas_doc(
            "3.1.0",
            json!({
                "Thing": {
                    "type": "object",
                    "properties": {
                        "a": { "type": "string" },
                        "b": { "type": "string" }
                    },
                    "not": { "type": "string" }
                }
            }),
        );
        let (_temp, ir, sink) = parse_value(&document);

        assert!(matches!(
            schema_named(&ir, "Thing"),
            SchemaNode::Object { properties, .. }
                if properties.iter().map(|(name, _, _)| name.as_str()).collect::<Vec<_>>()
                    == ["a", "b"]
        ));
        assert_eq!(unapplied_narrowing_warnings(&sink).len(), 1);
        assert!(matches!(
            schema_named(&ir, "Thing")
                .meta()
                .validation_applicators()
                .not
                .as_deref(),
            Some(SchemaNode::Primitive {
                ty: PrimitiveType::String,
                ..
            })
        ));
    }

    #[test]
    fn not_without_type_siblings_retains_its_validator_subschema() {
        let document = schemas_doc("3.1.0", json!({ "Thing": { "not": { "type": "string" } } }));
        let (_temp, ir, sink) = parse_value(&document);

        let schema = schema_named(&ir, "Thing");
        assert!(matches!(schema, SchemaNode::Any { .. }));
        assert!(matches!(
            schema.meta().validation_applicators().not.as_deref(),
            Some(SchemaNode::Primitive {
                ty: PrimitiveType::String,
                meta,
                ..
            }) if meta.source.json_pointer == "/components/schemas/Thing/not"
        ));
        assert_eq!(unapplied_narrowing_warnings(&sink).len(), 1);
    }

    #[test]
    fn not_of_empty_schema_lowers_the_outer_node_to_never() {
        let document = schemas_doc("3.1.0", json!({ "RejectAll": { "not": {} } }));
        let (_temp, ir, sink) = parse_value(&document);

        assert!(matches!(
            schema_named(&ir, "RejectAll"),
            SchemaNode::Never { meta }
                if meta.source.json_pointer == "/components/schemas/RejectAll"
                    && meta.validation_applicators().not.is_none()
        ));
        assert!(sink.as_slice().is_empty(), "{:?}", sink.as_slice());
    }

    #[test]
    fn not_of_true_schema_lowers_the_outer_node_to_never() {
        let document = schemas_doc("3.1.0", json!({ "RejectAll": { "not": true } }));
        let (_temp, ir, sink) = parse_value(&document);

        assert!(matches!(
            schema_named(&ir, "RejectAll"),
            SchemaNode::Never { meta }
                if meta.source.json_pointer == "/components/schemas/RejectAll"
                    && meta.validation_applicators().not.is_none()
        ));
        assert!(sink.as_slice().is_empty(), "{:?}", sink.as_slice());
    }

    #[test]
    fn annotations_do_not_block_not_of_everything_lowering() {
        let document = schemas_doc(
            "3.1.0",
            json!({ "RejectAll": { "not": { "description": "x" } } }),
        );
        let (_temp, ir, sink) = parse_value(&document);

        assert!(matches!(
            schema_named(&ir, "RejectAll"),
            SchemaNode::Never { meta }
                if meta.source.json_pointer == "/components/schemas/RejectAll"
                    && meta.validation_applicators().not.is_none()
        ));
        assert!(sink.as_slice().is_empty(), "{:?}", sink.as_slice());
    }

    #[test]
    fn not_of_never_schema_leaves_the_outer_node_unchanged() {
        let document = schemas_doc("3.1.0", json!({ "AcceptAll": { "not": false } }));
        let (_temp, ir, sink) = parse_value(&document);

        let schema = schema_named(&ir, "AcceptAll");
        assert!(matches!(schema, SchemaNode::Any { .. }));
        assert!(matches!(
            schema.meta().validation_applicators().not.as_deref(),
            Some(SchemaNode::Never { meta })
                if meta.source.json_pointer == "/components/schemas/AcceptAll/not"
        ));
        assert!(sink.as_slice().is_empty(), "{:?}", sink.as_slice());
    }

    /// `Unknown` is the parser's record that it could not represent something, and the validators
    /// artifact refuses on it rather than emitting a check. Rewriting one to `Never` because a `not`
    /// beside it proves emptiness would turn that refusal into a generated validator, so the
    /// unrepresentable node wins and the lowering stands aside.
    #[test]
    fn an_unrepresentable_node_is_not_rewritten_by_an_empty_not() {
        let document = schemas_doc("3.0.3", json!({ "UnknownNot": { "if": {}, "not": {} } }));
        let (_temp, ir, sink) = parse_value(&document);

        assert!(matches!(
            schema_named(&ir, "UnknownNot"),
            SchemaNode::Unknown { .. }
        ));
        let reported = format!("{:?}", sink.as_slice());
        assert!(
            sink.as_slice()
                .iter()
                .any(|diagnostic| diagnostic.code == CODE_UNSUPPORTED),
            "{reported}"
        );
    }

    /// The same rule as `an_empty_not_does_not_excuse_a_malformed_sibling`, for the other keyword
    /// that proves a schema empty. Both lowerings return, so both had to stop returning from inside
    /// the dispatch: emptiness is a statement about the instances a schema admits, not a licence to
    /// stop reading the document around it.
    #[test]
    fn an_empty_enum_does_not_excuse_a_malformed_sibling() {
        let document = schemas_doc(
            "3.1.0",
            json!({ "Bad": { "enum": [], "oneOf": "not-an-array" } }),
        );
        let (_temp, ir, sink) = parse_value(&document);

        assert!(matches!(schema_named(&ir, "Bad"), SchemaNode::Never { .. }));
        let reported = format!("{:?}", sink.as_slice());
        assert!(
            sink.as_slice()
                .iter()
                .any(|diagnostic| diagnostic.code == CODE_SHAPE
                    && diagnostic.json_pointer.as_deref() == Some("/components/schemas/Bad/oneOf")),
            "{reported}"
        );
        assert!(sink.has_errors(), "{:?}", sink.as_slice());
    }

    /// A schema object carrying a second independent piece is lowered to a conjunction, and the
    /// conjunction split hands the `not` to the typed branch rather than the wrapper. Reading only
    /// the wrapper left exactly these shapes rendering their reference while the validator beside
    /// them rejected every value — the divergence the whole rule exists to close, one shape over.
    #[test]
    fn an_empty_not_beside_another_piece_still_lowers_to_never() {
        let document = schemas_doc(
            "3.1.0",
            json!({
                "Base": { "type": "object", "properties": { "id": { "type": "string" } } },
                "TypedRefNot": {
                    "$ref": "#/components/schemas/Base",
                    "minProperties": 1,
                    "not": {}
                },
                "RefAndTypedNot": {
                    "$ref": "#/components/schemas/Base",
                    "type": "object",
                    "not": {}
                }
            }),
        );
        let (_temp, ir, sink) = parse_value(&document);

        for name in ["TypedRefNot", "RefAndTypedNot"] {
            let lowered = format!("{:?}", schema_named(&ir, name));
            assert!(
                matches!(schema_named(&ir, name), SchemaNode::Never { .. }),
                "{name}: {lowered}"
            );
        }
        assert!(sink.as_slice().is_empty(), "{:?}", sink.as_slice());
    }

    /// Nullability widens, and a schema that rejects every instance has nothing left to widen.
    /// Carried onto the lowered node it produced `never | null` on the types surface and
    /// `z.union([z.never(),z.null()])` in zod — both admitting the one value the schema is most
    /// explicit about rejecting.
    #[test]
    fn a_nullable_schema_with_an_empty_not_admits_nothing_at_all() {
        let document = schemas_doc(
            "3.0.3",
            json!({ "NullableReject": { "type": "string", "nullable": true, "not": {} } }),
        );
        let (_temp, ir, sink) = parse_value(&document);

        assert!(matches!(
            schema_named(&ir, "NullableReject"),
            SchemaNode::Never { meta } if !meta.nullable
        ));
        assert!(sink.as_slice().is_empty(), "{:?}", sink.as_slice());
    }

    /// The lowering runs after the whole dispatch, so a sibling keyword is still parsed and still
    /// validated. As an early return it swallowed the sibling's shape check too: this document
    /// generated successfully at exit 0, while the same document without the `not` is fatal.
    #[test]
    fn an_empty_not_does_not_excuse_a_malformed_sibling() {
        let document = schemas_doc(
            "3.1.0",
            json!({ "Bad": { "not": {}, "oneOf": "not-an-array" } }),
        );
        let (_temp, _ir, sink) = parse_value(&document);

        let reported = format!("{:?}", sink.as_slice());
        assert!(
            sink.as_slice()
                .iter()
                .any(|diagnostic| diagnostic.code == CODE_SHAPE
                    && diagnostic.json_pointer.as_deref() == Some("/components/schemas/Bad/oneOf")),
            "{reported}"
        );
        assert!(sink.has_errors(), "{:?}", sink.as_slice());
    }

    #[test]
    fn provably_empty_not_with_a_typed_sibling_emits_no_diagnostic() {
        let document = schemas_doc(
            "3.1.0",
            json!({ "RejectAll": { "type": "string", "not": true } }),
        );
        let (_temp, ir, sink) = parse_value(&document);

        assert!(matches!(
            schema_named(&ir, "RejectAll"),
            SchemaNode::Never { meta }
                if meta.source.json_pointer == "/components/schemas/RejectAll"
                    && meta.validation_applicators().not.is_none()
        ));
        assert!(sink.as_slice().is_empty(), "{:?}", sink.as_slice());
    }

    /// Lowering to `Never` is a `return`, so it has to happen after every sibling keyword has been
    /// diagnosed. Placed before them, it carried their diagnostics out of the function with it: a
    /// document whose `contains` the types surface cannot represent stopped reporting it at all.
    #[test]
    fn a_provably_empty_not_still_reports_its_sibling_keywords() {
        let document = schemas_doc(
            "3.1.0",
            json!({ "RejectAll": { "not": {}, "contains": { "type": "string" }, "if": { "type": "string" } } }),
        );
        let (_temp, ir, sink) = parse_value(&document);

        assert!(matches!(
            schema_named(&ir, "RejectAll"),
            SchemaNode::Never { .. }
        ));
        let reported: Vec<_> = sink
            .as_slice()
            .iter()
            .map(|diagnostic| (diagnostic.code, diagnostic.json_pointer.as_deref()))
            .collect();
        assert!(
            reported.contains(&(
                CODE_UNSUPPORTED,
                Some("/components/schemas/RejectAll/contains")
            )),
            "{reported:?}"
        );
        assert!(
            reported.contains(&(CODE_UNSUPPORTED, Some("/components/schemas/RejectAll/if"))),
            "{reported:?}"
        );
        // The `not` itself stays silent: it is proven empty, not unrepresentable.
        assert!(
            !reported
                .iter()
                .any(|(code, _)| *code == CODE_UNAPPLIED_NARROWING),
            "{reported:?}"
        );
    }

    #[test]
    fn constrained_not_warns_without_changing_the_outer_type() {
        let document = schemas_doc(
            "3.1.0",
            json!({ "Thing": { "type": "string", "not": { "const": "blocked" } } }),
        );
        let (_temp, ir, sink) = parse_value(&document);

        assert!(matches!(
            schema_named(&ir, "Thing"),
            SchemaNode::Primitive {
                ty: PrimitiveType::String,
                ..
            }
        ));
        let warnings = unapplied_narrowing_warnings(&sink);
        assert_eq!(warnings.len(), 1, "{:?}", sink.as_slice());
        assert_eq!(warnings[0].severity, Severity::Warning);
        assert_eq!(
            warnings[0].json_pointer.as_deref(),
            Some("/components/schemas/Thing/not")
        );
        assert_eq!(
            warnings[0].message,
            "schema keyword 'not' narrows validation but its constraint is not applied to the emitted type; the validators artifact enforces it instead"
        );
    }

    #[test]
    fn constrained_not_warns_under_openapi_30() {
        let document = schemas_doc(
            "3.0.3",
            json!({ "Thing": { "type": "string", "not": { "const": "blocked" } } }),
        );
        let (_temp, ir, sink) = parse_value(&document);

        assert!(matches!(
            schema_named(&ir, "Thing"),
            SchemaNode::Primitive {
                ty: PrimitiveType::String,
                ..
            }
        ));
        let warnings = unapplied_narrowing_warnings(&sink);
        assert_eq!(warnings.len(), 1, "{:?}", sink.as_slice());
        assert_eq!(warnings[0].severity, Severity::Warning);
        assert_eq!(
            warnings[0].json_pointer.as_deref(),
            Some("/components/schemas/Thing/not")
        );
    }

    #[test]
    fn property_names_warns_without_changing_the_outer_type() {
        let document = schemas_doc(
            "3.1.0",
            json!({
                "Thing": {
                    "type": "object",
                    "propertyNames": { "pattern": "^x" }
                }
            }),
        );
        let (_temp, ir, sink) = parse_value(&document);

        assert!(matches!(
            schema_named(&ir, "Thing"),
            SchemaNode::Object { .. }
        ));
        let warnings = unapplied_narrowing_warnings(&sink);
        assert_eq!(warnings.len(), 1, "{:?}", sink.as_slice());
        assert_eq!(warnings[0].severity, Severity::Warning);
        assert_eq!(
            warnings[0].json_pointer.as_deref(),
            Some("/components/schemas/Thing/propertyNames")
        );
        assert_eq!(
            warnings[0].message,
            "schema keyword 'propertyNames' narrows validation but its constraint is not applied to the emitted type; the validators artifact enforces it instead"
        );
    }

    #[test]
    fn pattern_properties_preserves_object_siblings_and_subschemas() {
        let document = schemas_doc(
            "3.1.0",
            json!({
                "Thing": {
                    "type": "object",
                    "properties": { "a": { "type": "string" } },
                    "patternProperties": { "^x": { "type": "string" } }
                }
            }),
        );
        let (_temp, ir, sink) = parse_value(&document);

        let schema = schema_named(&ir, "Thing");
        assert!(matches!(
            schema,
            SchemaNode::Object { properties, .. }
                if properties.iter().map(|(name, _, _)| name.as_str()).collect::<Vec<_>>()
                    == ["a"]
        ));
        assert!(matches!(
            schema
                .meta()
                .validation_applicators()
                .pattern_properties
                .as_slice(),
            [PatternProperty {
                pattern,
                schema: SchemaNode::Primitive {
                ty: PrimitiveType::String,
                ..
                },
                type_key: Some(PatternPropertyKey::Prefix(prefix)),
            }] if pattern == "^x" && prefix == "x"
        ));
        assert!(sink.as_slice().is_empty(), "{:?}", sink.as_slice());
    }

    #[test]
    fn pattern_property_type_keys_accept_only_faithful_literal_key_spaces() {
        assert_eq!(
            pattern_property_type_key(r"prefix\."),
            Some(PatternPropertyKey::Contains("prefix.".to_owned()))
        );
        assert_eq!(
            pattern_property_type_key("$"),
            Some(PatternPropertyKey::All)
        );
        assert_eq!(pattern_property_type_key(r"\d"), None);
        assert_eq!(pattern_property_type_key(r"trailing\"), None);
    }

    #[test]
    fn new_applicator_maps_are_sorted_or_diagnosed_and_contains_retains_bounds() {
        let document = schemas_doc(
            "3.1.0",
            json!({
                "Valid": {
                    "patternProperties": {
                        "^z": { "type": "string" },
                        "^a": { "type": "integer" }
                    },
                    "contains": { "type": "number" },
                    "minContains": 0,
                    "maxContains": 2,
                    "dependentSchemas": {
                        "z": { "required": ["a"] },
                        "a": { "required": ["z"] }
                    }
                },
                "MalformedPatterns": {
                    "patternProperties": []
                },
                "MalformedDependencies": {
                    "dependentSchemas": []
                },
                "MalformedMinContains": {
                    "minContains": -1
                },
                "MalformedMaxContains": {
                    "maxContains": 1.5
                }
            }),
        );
        let (_temp, ir, sink) = parse_value(&document);

        let valid = schema_named(&ir, "Valid").meta().validation_applicators();
        assert_eq!(
            valid
                .pattern_properties
                .iter()
                .map(|pattern| pattern.pattern.as_str())
                .collect::<Vec<_>>(),
            ["^a", "^z"]
        );
        assert!(matches!(
            valid.contains.as_deref(),
            Some(ContainsApplicator {
                min_contains: Some(0),
                max_contains: Some(2),
                ..
            })
        ));
        assert_eq!(
            valid
                .dependent_schemas
                .iter()
                .map(|(name, _)| name.as_str())
                .collect::<Vec<_>>(),
            ["z", "a"]
        );
        assert_eq!(
            sink.as_slice()
                .iter()
                .filter(|diagnostic| diagnostic.code == CODE_SHAPE)
                .count(),
            4
        );
    }

    #[test]
    fn reports_undeclared_path_parameter() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/pets/{id}": {
                    "get": { "responses": { "200": { "description": "ok" } } }
                }
            }
        });
        let (_temp, graph) = graph_for(&document);
        let mut sink = DiagnosticSink::new();
        let _ir = parse(&graph, &mut sink).expect("IR");
        assert!(
            sink.as_slice()
                .iter()
                .any(|diagnostic| diagnostic.code == CODE_PATH_PARAMETER)
        );
    }

    #[test]
    fn malformed_openapi_shapes_report_each_diagnostic_path() {
        for document in [
            json!({ "openapi": "3.1.0", "paths": [] }),
            json!({ "openapi": "3.1.0", "components": { "schemas": [] } }),
        ] {
            let (_temp, _ir, sink) = parse_value(&document);
            assert!(sink.has_errors());
            assert!(
                sink.as_slice()
                    .iter()
                    .any(|diagnostic| diagnostic.code == CODE_SHAPE)
            );
        }

        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/scalar": 7,
                "/bad-operation": { "get": false },
                "/missing-responses": { "post": {} },
                "/bad-external": {
                    "put": { "externalDocs": [], "responses": {} },
                    "patch": { "externalDocs": {}, "responses": {} }
                },
                "/bad-collections": {
                    "parameters": {},
                    "get": {
                        "parameters": {},
                        "requestBody": 7,
                        "responses": []
                    }
                },
                "/params/{id}": {
                    "parameters": [
                        7,
                        { "in": "query", "schema": { "type": "string" } },
                        { "name": "bad", "in": "formData", "schema": { "type": "string" } },
                        { "name": "id", "in": "path", "required": true, "schema": { "type": "string" } },
                        { "name": "query", "in": "query" },
                        { "name": "header", "in": "header", "schema": { "type": "integer" } },
                        { "name": "cookie", "in": "cookie", "schema": { "type": "boolean" } },
                        { "name": "extra", "in": "path", "schema": { "type": "string" } }
                    ],
                    "get": {
                        "requestBody": { "content": [] },
                        "responses": {
                            "invalid": { "description": "bad status" },
                            "200": 7,
                            "201": { "description": 7, "content": [] },
                            "2XX": {
                                "description": "range",
                                "content": {
                                    "application/json": {
                                        "example": { "id": 1 },
                                        "examples": {
                                            "named": { "value": { "id": 2 } },
                                            "ignored": { "summary": "no value" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        });
        let (_temp, ir, sink) = parse_value(&document);
        assert!(!ir.operations.is_empty());
        for code in [
            CODE_SHAPE,
            CODE_UNSUPPORTED,
            CODE_RESPONSE_STATUS,
            CODE_PATH_PARAMETER,
        ] {
            assert!(
                sink.as_slice()
                    .iter()
                    .any(|diagnostic| diagnostic.code == code)
            );
        }
    }

    #[test]
    fn lowercase_response_status_key_names_casing_as_the_cause() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/pets": {
                    "get": {
                        "responses": {
                            "200": { "description": "ok" },
                            "4xx": { "description": "client error" }
                        }
                    }
                }
            }
        });
        let (_temp, _ir, sink) = parse_value(&document);
        assert!(sink.as_slice().iter().any(|diagnostic| {
            diagnostic.code == CODE_RESPONSE_STATUS_CASE
                && diagnostic.severity == Severity::Warning
                && diagnostic.message.contains("'4xx'")
                && diagnostic.message.contains("'4XX'")
        }));
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
    }

    /// A mapping value that is not a JSON string cannot name a schema, so it drops out of tag
    /// resolution the same way a dangling one does — but silently dropping it would make a
    /// malformed entry quieter than a dangling one, which warns from the emitter.
    #[test]
    fn a_non_string_mapping_value_warns_and_drops() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {},
            "components": { "schemas": {
                "Cat": { "type": "object", "properties": { "kind": { "type": "string" } } },
                "Pet": {
                    "oneOf": [{ "$ref": "#/components/schemas/Cat" }],
                    "discriminator": { "propertyName": "kind", "mapping": { "cat": "Cat", "bad": 7 } }
                }
            } }
        });
        let (_temp, ir, sink) = parse_value(&document);
        let flagged: Vec<_> = sink
            .as_slice()
            .iter()
            .filter(|diagnostic| diagnostic.code == CODE_MAPPING_VALUE_SHAPE)
            .collect();
        assert_eq!(flagged.len(), 1, "{:?}", sink.as_slice());
        assert_eq!(flagged[0].severity, Severity::Warning);
        assert_eq!(
            flagged[0].message,
            "discriminator mapping value for 'bad' is not a string; the entry is dropped and contributes no tag"
        );
        assert_eq!(
            flagged[0].json_pointer.as_deref(),
            Some("/components/schemas/Pet/discriminator")
        );
        // The well-formed sibling entry survives; only the malformed one drops.
        let discriminator = ir
            .schemas
            .iter()
            .find_map(|schema| match &schema.schema {
                SchemaNode::OneOf { discriminator, .. } => discriminator.as_deref(),
                _ => None,
            })
            .expect("the oneOf carries a discriminator");
        assert_eq!(
            discriminator
                .mapping
                .iter()
                .map(|(tag, target)| (tag.as_str(), target.value.as_str()))
                .collect::<Vec<_>>(),
            [("cat", "Cat")]
        );
    }

    /// A discriminator is read only beside `oneOf` or `anyOf`, and every other dispatch path drops
    /// it, so the drop is reported rather than left silent.
    #[test]
    fn a_discriminator_without_a_union_warns_in_every_version() {
        let warnings = |version: &str, schemas: Value| {
            let (_temp, _ir, sink) = parse_value(&json!({
                "openapi": version,
                "paths": {},
                "components": { "schemas": schemas }
            }));
            sink.as_slice()
                .iter()
                .filter(|diagnostic| diagnostic.code == "OASTS2222")
                .map(|diagnostic| {
                    (
                        diagnostic.severity,
                        diagnostic.json_pointer.as_deref().map(str::to_owned),
                        diagnostic.message.to_string(),
                    )
                })
                .collect::<Vec<_>>()
        };
        let warned = |pointer: &str| {
            vec![(
                Severity::Warning,
                Some(pointer.to_owned()),
                "'discriminator' without 'oneOf' or 'anyOf' is valid but generates no union; schemas extending this one through 'allOf' stay intersections and the discriminator is ignored"
                    .to_owned(),
            )]
        };
        let discriminator = json!({ "propertyName": "kind" });
        let cat = json!({ "$ref": "#/components/schemas/Cat" });
        let pet_pointer = "/components/schemas/Pet/discriminator";
        let silent = json!([
            { "oneOf": [cat], "discriminator": discriminator },
            { "anyOf": [cat], "discriminator": discriminator },
            { "oneOf": [cat], "anyOf": [cat], "discriminator": discriminator },
            { "allOf": [cat], "oneOf": [cat], "discriminator": discriminator },
            { "allOf": [cat], "anyOf": [cat], "discriminator": discriminator },
            { "type": "object", "properties": { "discriminator": { "type": "string" } } }
        ]);
        let warning_shapes = json!([
            { "type": "object", "discriminator": discriminator },
            { "allOf": [cat], "discriminator": discriminator },
            { "$ref": "#/components/schemas/Cat", "discriminator": discriminator },
            { "allOf": [cat], "type": "object", "discriminator": discriminator },
            { "not": {}, "discriminator": discriminator },
            { "if": {}, "discriminator": discriminator }
        ]);
        for version in ["3.0.3", "3.1.0", "3.2.0"] {
            for shape in warning_shapes.as_array().expect("shape list") {
                assert_eq!(
                    warnings(
                        version,
                        json!({ "Pet": shape, "Cat": { "type": "object" } })
                    ),
                    warned(pet_pointer),
                    "{version} {shape}"
                );
            }
            for shape in silent.as_array().expect("shape list") {
                assert_eq!(
                    warnings(
                        version,
                        json!({ "Pet": shape, "Cat": { "type": "object" } })
                    ),
                    [],
                    "{version} {shape}"
                );
            }
            assert_eq!(
                warnings(
                    version,
                    json!({ "Holder": { "type": "object", "properties": {
                        "pet": { "type": "object", "discriminator": discriminator }
                    } } })
                ),
                warned("/components/schemas/Holder/properties/pet/discriminator"),
                "{version}"
            );
        }
        for version in ["3.1.0", "3.2.0"] {
            for shape in [
                json!({ "prefixItems": [{ "type": "string" }], "discriminator": discriminator }),
                json!({ "$recursiveRef": "#", "discriminator": discriminator }),
            ] {
                assert_eq!(
                    warnings(version, json!({ "Pet": shape })),
                    warned(pet_pointer),
                    "{version} {shape}"
                );
            }
        }
    }

    #[test]
    fn a_discriminator_that_is_not_an_object_without_a_union_does_not_warn() {
        for version in ["3.0.3", "3.1.0", "3.2.0"] {
            for discriminator in [json!("kind"), Value::Null] {
                let (_temp, _ir, sink) = parse_value(&json!({
                    "openapi": version,
                    "paths": {},
                    "components": { "schemas": {
                        "Pet": { "type": "object", "discriminator": discriminator }
                    } }
                }));
                assert!(
                    sink.as_slice().is_empty(),
                    "{version} {discriminator}: {:?}",
                    sink.as_slice()
                );
            }
        }
    }

    #[test]
    fn a_discriminator_without_a_union_is_blamed_on_the_document_that_wrote_it() {
        let entry = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {},
            "components": { "schemas": {
                "Ext": { "$ref": "lib.json#/components/schemas/Pet" }
            } }
        });
        let library = json!({
            "openapi": "3.1.0",
            "info": { "title": "lib", "version": "1" },
            "components": { "schemas": {
                "Pet": { "type": "object", "discriminator": { "propertyName": "kind" } }
            } }
        });
        let (_temp, _ir, sink) = parse_documents(&[("openapi.json", entry), ("lib.json", library)]);
        let sites = sink
            .as_slice()
            .iter()
            .filter(|diagnostic| diagnostic.code == "OASTS2222")
            .map(|diagnostic| {
                (
                    diagnostic
                        .source_id
                        .as_deref()
                        .and_then(|id| id.rsplit('/').next())
                        .map(str::to_owned),
                    diagnostic.json_pointer.as_deref().map(str::to_owned),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            sites,
            [(
                Some("lib.json".to_owned()),
                Some("/components/schemas/Pet/discriminator".to_owned())
            )]
        );
    }

    #[test]
    fn schema_parser_covers_every_shape_and_dialect_branch() {
        let document: Value = serde_json::from_str(
            r##"{
                "openapi":"3.1.0",
                "components":{"schemas":{
                    "AnyBoolean":true,
                    "NeverBoolean":false,
                    "BadScalar":7,
                    "AllOf":{"allOf":[{"type":"string"}]},
                    "BadAllOf":{"allOf":{}},
                    "OneOf":{"oneOf":[{"type":"string"},{"type":"integer"}],"discriminator":{"propertyName":"kind","mapping":{"text":"#/components/schemas/String","bad":7}}},
                    "NoDiscriminatorObject":{"oneOf":[],"discriminator":[]},
                    "NoDiscriminatorProperty":{"oneOf":[],"discriminator":{}},
                    "NoDiscriminatorString":{"oneOf":[],"discriminator":{"propertyName":7}},
                    "AnyOf":{"anyOf":[{"type":"boolean"}]},
                    "TupleAllowed":{"prefixItems":[{"type":"string"}]},
                    "TupleForbidden":{"prefixItems":[],"items":false},
                    "TupleSchema":{"prefixItems":[],"items":{"type":"number"}},
                    "TupleBadPrefix":{"prefixItems":{},"items":true},
                    "TypeArrayBad":{"type":[7]},
                    "TypeArrayNull":{"type":["null"]},
                    "TypeArrayOne":{"type":["integer"]},
                    "TypeArrayMany":{"type":["string","number","integer","boolean","object","null"]},
                    "String":{"type":"string","format":"custom","enum":["a"],"const":"a"},
                    "Number":{"type":"number"},
                    "Integer":{"type":"integer"},
                    "Boolean":{"type":"boolean"},
                    "Null":{"type":"null"},
                    "UnknownType":{"type":"funky"},
                    "ObjectDefault":{"type":"object"},
                    "ObjectClosed":{"type":"object","additionalProperties":false},
                    "ObjectSchema":{"required":["id",7],"properties":{"id":{"type":"integer","readOnly":true,"writeOnly":true,"deprecated":true,"description":"identifier","default":1,"examples":[1]}},"additionalProperties":{"type":"string"}},
                    "InferredObject":{"properties":{}},
                    "InferredAdditional":{"additionalProperties":true},
                    "ArrayNoItems":{"type":"array"},
                    "ArrayItems":{"items":{"type":"string"}},
                    "InferredString":{"const":"x"},
                    "InferredInteger":{"const":1},
                    "InferredNumber":{"const":1.5},
                    "InferredBoolean":{"const":true},
                    "InferredNull":{"const":null},
                    "NotInferredArray":{"const":[]},
                    "NotInferredObject":{"const":{}},
                    "BadExamples":{"type":"string","examples":"bad"},
                    "Unsupported":{"not":{"type":"string"}},
                    "Unconstrained":{}
                }}
            }"##,
        )
        .expect("schema corpus should be valid JSON");
        let (_temp, ir, sink) = parse_value(&document);
        assert_eq!(
            ir.schemas.len(),
            document["components"]["schemas"]
                .as_object()
                .expect("schemas")
                .len()
        );
        assert!(
            sink.as_slice()
                .iter()
                .any(|diagnostic| diagnostic.code == CODE_SHAPE)
        );
        assert!(
            sink.as_slice()
                .iter()
                .any(|diagnostic| diagnostic.code == CODE_UNSUPPORTED)
        );

        let v30 = json!({
            "openapi": "3.0.3",
            "components": {
                "schemas": {
                    "Boolean": true,
                    "Const": { "const": 1 },
                    "Tuple": { "prefixItems": [] },
                    "TypeArray": { "type": ["string", "null"] },
                    "Null": { "type": "null" },
                    "Example": { "type": "string", "example": "value" }
                }
            }
        });
        let (_temp, ir, sink) = parse_value(&v30);
        assert_eq!(ir.schemas.len(), 6);
        assert!(
            sink.as_slice()
                .iter()
                .filter(|diagnostic| diagnostic.code == CODE_UNSUPPORTED)
                .count()
                >= 5
        );
    }

    #[test]
    fn parser_resolves_reusable_objects_and_schema_references() {
        let document = json!({
            "openapi": "3.1.0",
            "x-path": {
                "get": {
                    "parameters": [{ "$ref": "#/components/parameters/Id" }],
                    "requestBody": { "$ref": "#/components/requestBodies/Body" },
                    "responses": { "200": { "$ref": "#/components/responses/Ok" } }
                }
            },
            "paths": { "/pets/{id}": { "$ref": "#/x-path" } },
            "components": {
                "parameters": {
                    "Id": { "name": "id", "in": "path", "required": true, "schema": { "type": "string" } }
                },
                "requestBodies": {
                    "Body": { "required": true, "content": { "application/json": { "schema": { "$ref": "#/components/schemas/Pet" } } } }
                },
                "responses": {
                    "Ok": { "description": "ok", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/Pet" } } } }
                },
                "schemas": { "Pet": { "type": "object" } }
            }
        });
        let (_temp, ir, sink) = parse_value(&document);
        assert_eq!(ir.operations.len(), 1);
        assert_eq!(ir.operations[0].parameters.len(), 1);
        assert!(ir.operations[0].request_body.is_some());
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
    }

    #[test]
    fn schema_reference_failure_retains_unknown_ir() {
        let temp = TempDir::new().expect("temp directory");
        let config = json!({
            "schemaVersion": 1,
            "input": { "path": "openapi.json" },
            "output": "generated"
        });
        std::fs::write(
            temp.path().join("oasts.json"),
            serde_json::to_vec(&config).expect("config"),
        )
        .expect("write config");
        std::fs::write(
            temp.path().join("openapi.json"),
            br#"{"openapi":"3.1.0","paths":{"/pets":{"$ref":"other.json#/Path"}},"components":{"schemas":{"Pet":{"$ref":"other.json#/Pet"}}}}"#,
        )
        .expect("write entry");
        std::fs::write(
            temp.path().join("other.json"),
            br#"{"Path":{"get":{"responses":{"200":{"description":"ok"}}}},"Pet":{"type":"string"}}"#,
        )
        .expect("write target");
        let resolved = load_single(Some(Path::new("oasts.json")), temp.path()).expect("config");
        let mut load_sink = DiagnosticSink::new();
        let graph =
            load_graph(&resolved, &mut InputRecorder::off(), &mut load_sink).expect("graph");
        std::fs::remove_file(temp.path().join("other.json")).expect("remove target");

        let mut sink = DiagnosticSink::new();
        let ir = parse(&graph, &mut sink).expect("IR");
        assert!(matches!(ir.schemas[0].schema, SchemaNode::Unknown { .. }));
        assert!(
            sink.as_slice()
                .iter()
                .any(|diagnostic| diagnostic.code == CODE_RECURSIVE_REF_TARGET)
        );
    }

    #[test]
    fn parsing_helpers_cover_boundaries_and_all_value_domains() {
        assert!(parse_path_template("/").is_empty());
        assert_eq!(parse_path_template("plain").len(), 1);
        assert_eq!(parse_path_template("/pre{id}post").len(), 1);
        assert_eq!(parse_path_template("/unclosed{").len(), 1);
        assert_eq!(parse_path_template("/{}tail").len(), 1);
        assert_eq!(
            parse_response_status("2XX"),
            Some(ResponseStatus::Range("2XX".to_owned()))
        );
        for invalid in ["", "099", "600", "20X", "2000"] {
            assert_eq!(parse_response_status(invalid), None);
        }
        let media = canonical_content_key("!#$%&'*+-.^_`|~/!#$%&'*+-.^_`|~")
            .expect("RFC 9110 token characters");
        assert_eq!(media.full, "!#$%&'*+-.^_`|~/!#$%&'*+-.^_`|~");
        for malformed in ["type/", "/subtype", "type/subtype/extra", "type /subtype"] {
            assert!(canonical_content_key(malformed).is_err());
        }
        let parameterized = canonical_content_key("type/subtype;parameter=value")
            .expect("parameterized media type");
        assert_eq!(parameterized.full, "type/subtype;parameter=value");

        for (value, ty, expected) in [
            (json!("x"), PrimitiveType::String, true),
            (json!(1), PrimitiveType::Integer, true),
            (json!(1.5), PrimitiveType::Integer, false),
            (json!(1.5), PrimitiveType::Number, true),
            (json!(true), PrimitiveType::Boolean, true),
            (Value::Null, PrimitiveType::Null, true),
            (json!([]), PrimitiveType::String, false),
        ] {
            assert_eq!(value_matches_primitive(&value, ty), expected);
        }
        for (raw, expected) in [
            ("1e999999999999999999999999", true),
            ("1e-999999999999999999999999", false),
        ] {
            let number = raw.parse().expect("arbitrary-precision JSON number");
            assert_eq!(json_number_is_mathematical_integer(&number), expected);
        }

        let constrained = json!({
            "type": "string",
            "format": "custom",
            "minLength": 1,
            "maxLength": 2,
            "pattern": "x",
            "minimum": 0,
            "maximum": 3,
            "exclusiveMinimum": 0,
            "exclusiveMaximum": 3,
            "multipleOf": 1,
            "minItems": 1,
            "maxItems": 2,
            "uniqueItems": true,
            "minProperties": 1,
            "maxProperties": 2
        });
        let constrained = constrained.as_object().expect("object");
        let numeric = collect_numeric_constraints(constrained, OasVersion::V3_1);
        assert_eq!(collect_constraints(constrained, &numeric).len(), 14);
        for format in [
            "byte",
            "binary",
            "date",
            "date-time",
            "time",
            "password",
            "uuid",
            "uri",
            "email",
            "hostname",
            "ipv4",
            "ipv6",
            "uri-reference",
            "duration",
        ] {
            assert!(is_consumed_format("string", format));
        }
        for format in ["float", "double"] {
            assert!(is_consumed_format("number", format));
        }
        for format in ["int32", "int64"] {
            assert!(is_consumed_format("integer", format));
        }
        assert!(!is_consumed_format("object", "uuid"));
        assert_eq!(append_pointer("/a", "b/c~d"), "/a/b~1c~0d");
    }

    #[test]
    fn operation_parameter_override_and_unknown_source_are_deterministic() {
        let source = SourceRef::new("source", "/parameter");
        let schema = SchemaNode::Any {
            meta: SchemaMeta::default(),
        };
        let parameter = |name: &str, location| Param {
            name: name.to_owned(),
            location,
            required: false,
            deprecated: false,
            description: None,
            schema: schema.clone(),
            content_media_type: None,
            style: None,
            explode: None,
            allow_reserved: false,
            source: source.clone(),
        };
        let path = vec![
            parameter("same", ParamLocation::Query),
            parameter("keep", ParamLocation::Header),
        ];
        let merged = merge_parameters(&path, vec![parameter("same", ParamLocation::Query)]);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].name, "keep");
    }

    #[test]
    fn parsed_meta_boxes_are_canonical() {
        // The boxed sparse groups' invariant: `Some(boxed)` always holds a non-default
        // value (box_if_populated is the sanctioned constructor). Derived SchemaMeta
        // equality feeds allOf merge decisions in the emitter, so a `Some(default)`
        // escaping the parser would silently flip merges. Walk every node of the two
        // constraint-heavy fixtures and assert canonical form throughout.
        fn non_default<T: Default + PartialEq>(group: &Option<Box<T>>) -> bool {
            match group.as_deref() {
                None => true,
                Some(value) => *value != T::default(),
            }
        }
        fn assert_canonical(schema: &SchemaNode) {
            let meta = schema.meta();
            assert!(non_default(&meta.enum_extensions));
            assert!(non_default(&meta.numeric_constraints));
            assert!(non_default(&meta.string_constraints));
            assert!(non_default(&meta.array_constraints));
            assert!(non_default(&meta.object_constraints));
            match schema {
                SchemaNode::Object {
                    properties,
                    additional_properties,
                    ..
                } => {
                    for (_, property, _) in properties {
                        assert_canonical(property);
                    }
                    if let AdditionalProperties::Allowed(Some(schema))
                    | AdditionalProperties::Schema(schema) = additional_properties
                    {
                        assert_canonical(schema);
                    }
                }
                SchemaNode::Array { items, .. } => assert_canonical(items),
                SchemaNode::Tuple {
                    prefix_items, rest, ..
                } => {
                    for item in prefix_items {
                        assert_canonical(item);
                    }
                    if let TupleRest::Schema(schema) = rest {
                        assert_canonical(schema);
                    }
                }
                SchemaNode::AllOf { branches, .. }
                | SchemaNode::OneOf { branches, .. }
                | SchemaNode::AnyOf { branches, .. } => {
                    for branch in branches {
                        assert_canonical(branch);
                    }
                }
                SchemaNode::Ref { .. }
                | SchemaNode::Primitive { .. }
                | SchemaNode::Finite { .. }
                | SchemaNode::Any { .. }
                | SchemaNode::Never { .. }
                | SchemaNode::Unknown { .. } => {}
            }
        }

        for fixture_name in ["pathological-3.1", "validators-showcase-3.1"] {
            let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../fixtures")
                .join(fixture_name);
            let config = crate::config::load_single(Some(&fixture.join("oasts.yaml")), &fixture)
                .expect("fixture config loads");
            let mut sink = DiagnosticSink::new();
            let graph = crate::loader::load_graph(&config, &mut InputRecorder::off(), &mut sink)
                .expect("fixture graph loads");
            let ir = parse(&graph, &mut sink).expect("fixture parses");
            assert!(!sink.has_errors(), "{fixture_name}: {:#?}", sink.as_slice());
            for schema in &ir.schemas {
                assert_canonical(&schema.schema);
            }
            for operation in &ir.operations {
                for parameter in &operation.parameters {
                    assert_canonical(&parameter.schema);
                }
            }
        }

        // The corpus never produces `Allowed(Some(_))`; cover that walk arm directly.
        let open = SchemaNode::Object {
            properties: Vec::new(),
            additional_properties: AdditionalProperties::Allowed(Some(Box::new(SchemaNode::Any {
                meta: SchemaMeta::default(),
            }))),
            dependent_required: Vec::new(),
            finite: None,
            extra_required: Vec::new(),
            meta: SchemaMeta::default(),
        };
        assert_canonical(&open);

        // The walked fixtures never populate the enum-extension group; check its
        // canonicality predicate directly for both the populated and default shapes.
        assert!(non_default(&Some(Box::new(EnumExtensionData {
            enum_varnames: Some(json!(["A"])),
            ..EnumExtensionData::default()
        }))));
        assert!(!non_default(&Some(Box::new(EnumExtensionData::default()))));

        // The walked fixtures have no tuple carrying a rest schema; cover both rest arms.
        for rest in [
            TupleRest::Schema(Box::new(SchemaNode::Any {
                meta: SchemaMeta::default(),
            })),
            TupleRest::Allowed,
        ] {
            let tuple = SchemaNode::Tuple {
                prefix_items: Vec::new(),
                rest,
                finite: None,
                meta: SchemaMeta::default(),
            };
            assert_canonical(&tuple);
        }
    }

    #[test]
    fn collect_schema_refs_descends_into_tuple_rest_schemas() {
        let reference = |pointer: &str| SchemaNode::Ref {
            target: SchemaRef {
                source_id: "entry".to_owned(),
                json_pointer: pointer.to_owned(),
            },
            meta: SchemaMeta::default(),
        };
        let tuple = SchemaNode::Tuple {
            prefix_items: vec![reference("/$defs/First")],
            rest: TupleRest::Schema(Box::new(reference("/$defs/Rest"))),
            finite: None,
            meta: SchemaMeta::default(),
        };

        let mut refs = Vec::new();
        collect_schema_refs(&tuple, &mut refs);

        assert_eq!(
            refs.iter()
                .map(|(target, _)| target.json_pointer.as_str())
                .collect::<Vec<_>>(),
            ["/$defs/First", "/$defs/Rest"]
        );

        let open_tuple = SchemaNode::Tuple {
            prefix_items: vec![reference("/$defs/Only")],
            rest: TupleRest::Allowed,
            finite: None,
            meta: SchemaMeta::default(),
        };
        let mut refs = Vec::new();
        collect_schema_refs(&open_tuple, &mut refs);
        assert_eq!(refs.len(), 1);
    }

    /// A `$ref` is resolved and validated by the loader before parsing, but a discriminator
    /// `mapping` value is not — nothing upstream ever looks at it. Vendor documents ship mappings
    /// that point at pointers resolving to nothing, so materialization has to walk past one
    /// instead of trusting the loader's guarantee and unwrapping.
    ///
    /// The `$defs` reference is what puts materialization on the path at all; without it a
    /// single-document input returns before the worklist runs.
    #[test]
    fn a_discriminator_mapping_naming_nothing_does_not_abort_materialization() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": { "/value": { "get": {
                "operationId": "readValue",
                "responses": { "200": {
                    "description": "ok",
                    "content": { "application/json": { "schema": {
                        "$ref": "#/$defs/Wrapper"
                    } } }
                } }
            } } },
            "$defs": {
                "Wrapper": {
                    "oneOf": [
                        { "$ref": "#/components/schemas/Cat" },
                        { "$ref": "#/components/schemas/Dog" }
                    ],
                    "discriminator": {
                        "propertyName": "kind",
                        "mapping": {
                            "cat": "#/components/schemas/Cat",
                            "ghost": "#/paths/~1value/get/responses/200/content/application~1json/schema/allOf/0"
                        }
                    }
                }
            },
            "components": { "schemas": {
                "Cat": { "type": "object", "properties": { "kind": { "const": "cat" } } },
                "Dog": { "type": "object", "properties": { "kind": { "const": "dog" } } }
            } }
        });

        let (_temp, ir, sink) = parse_value(&document);

        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        // The resolvable half of the mapping still reaches its component, so the dangling entry
        // is skipped rather than aborting the walk that would have materialized it.
        let names: Vec<&str> = ir
            .schemas
            .iter()
            .map(|schema| schema.name.as_str())
            .collect();
        assert!(names.contains(&"Cat"), "{names:?}");
    }

    #[test]
    fn a_lowercase_status_range_is_accepted_and_canonicalized() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": { "/pets": { "get": {
                "operationId": "listPets",
                "responses": {
                    "200": { "description": "ok" },
                    "4xx": { "description": "client error" }
                }
            } } }
        });

        let (_temp, ir, sink) = parse_value(&document);

        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        let statuses: Vec<&ResponseStatus> = ir.operations[0]
            .responses
            .iter()
            .map(|response| &response.status)
            .collect();
        assert!(
            statuses.contains(&&ResponseStatus::Range("4XX".to_owned())),
            "a lowercase range is stored in its canonical form: {statuses:?}"
        );
        let diagnostics = sink.as_slice();
        let reported = diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == CODE_RESPONSE_STATUS_CASE);
        assert!(reported, "{diagnostics:#?}");
    }

    #[test]
    fn an_uppercase_status_range_is_accepted_without_a_warning() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": { "/pets": { "get": {
                "operationId": "listPets",
                "responses": { "4XX": { "description": "client error" } }
            } } }
        });

        let (_temp, ir, sink) = parse_value(&document);

        assert!(sink.as_slice().is_empty(), "{:#?}", sink.as_slice());
        assert_eq!(
            ir.operations[0].responses[0].status,
            ResponseStatus::Range("4XX".to_owned())
        );
    }

    #[test]
    fn two_status_keys_naming_one_range_are_rejected() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": { "/pets": { "get": {
                "operationId": "listPets",
                "responses": {
                    "4XX": { "description": "client error" },
                    "4xx": { "description": "the same range again" }
                }
            } } }
        });

        let (_temp, _ir, sink) = parse_value(&document);

        let diagnostics = sink.as_slice();
        let reported = diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == CODE_RESPONSE_STATUS_DUPLICATE);
        assert!(reported, "{diagnostics:#?}");
    }

    #[test]
    fn a_status_key_that_is_neither_a_code_nor_a_range_is_still_rejected() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": { "/pets": { "get": {
                "operationId": "listPets",
                "responses": { "nonsense": { "description": "no" } }
            } } }
        });

        let (_temp, _ir, sink) = parse_value(&document);

        let diagnostics = sink.as_slice();
        let reported = diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == CODE_RESPONSE_STATUS);
        assert!(reported, "{diagnostics:#?}");
    }

    #[test]
    fn operations_carry_tags_and_the_raw_path() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/": { "get": { "operationId": "root", "responses": { "204": { "description": "ok" } } } },
                "/pets/{petId}": {
                    "get": {
                        "operationId": "readPet",
                        "tags": ["pets", "public"],
                        "parameters": [
                            { "name": "petId", "in": "path", "required": true, "schema": { "type": "string" } }
                        ],
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            },
            "webhooks": {
                "petCreated": {
                    "post": { "operationId": "onPet", "tags": ["events"], "responses": { "204": { "description": "ok" } } }
                }
            }
        });

        let (_temp, ir, sink) = parse_value(&document);

        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        let root = ir
            .operations
            .iter()
            .find(|operation| operation.operation_id.as_deref() == Some("root"))
            .expect("root operation");
        assert_eq!(root.path.as_deref(), Some("/"));
        assert!(root.tags.is_empty());

        let read = ir
            .operations
            .iter()
            .find(|operation| operation.operation_id.as_deref() == Some("readPet"))
            .expect("readPet operation");
        assert_eq!(read.path.as_deref(), Some("/pets/{petId}"));
        assert_eq!(read.tags, vec!["pets".to_owned(), "public".to_owned()]);

        let hook = &ir.webhooks[0].operations[0];
        assert_eq!(hook.path, None, "a webhook operation has no path");
        assert_eq!(hook.tags, vec!["events".to_owned()]);
    }

    #[test]
    fn malformed_tags_are_skipped_rather_than_diagnosed() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/pets": {
                    "get": { "operationId": "listPets", "tags": "pets", "responses": { "204": { "description": "ok" } } },
                    "post": { "operationId": "addPet", "tags": ["pets", 7], "responses": { "204": { "description": "ok" } } }
                }
            }
        });

        let (_temp, ir, sink) = parse_value(&document);

        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        let list = ir
            .operations
            .iter()
            .find(|operation| operation.operation_id.as_deref() == Some("listPets"))
            .expect("listPets operation");
        assert!(
            list.tags.is_empty(),
            "a non-array tags value yields no tags"
        );
        let add = ir
            .operations
            .iter()
            .find(|operation| operation.operation_id.as_deref() == Some("addPet"))
            .expect("addPet operation");
        assert_eq!(
            add.tags,
            vec!["pets".to_owned()],
            "a non-string entry is skipped"
        );
    }

    fn versioned_response_document(version: &str, response: Value) -> Value {
        json!({
            "openapi": version,
            "paths": {
                "/r": { "get": { "responses": { "200": response } } }
            }
        })
    }

    fn codes_at<'a>(sink: &'a DiagnosticSink, pointer: &str) -> Vec<(&'a str, Severity)> {
        sink.as_slice()
            .iter()
            .filter(|diagnostic| diagnostic.json_pointer.as_deref() == Some(pointer))
            .map(|diagnostic| (diagnostic.code, diagnostic.severity))
            .collect()
    }

    #[test]
    fn response_description_is_optional_from_3_2_only() {
        for (version, expected) in [
            ("3.0.4", vec![(CODE_SHAPE, Severity::Error)]),
            ("3.1.2", vec![(CODE_SHAPE, Severity::Error)]),
            ("3.2.0", vec![]),
        ] {
            let (_temp, ir, sink) = parse_value(&versioned_response_document(version, json!({})));
            assert_eq!(
                codes_at(&sink, "/paths/~1r/get/responses/200"),
                expected,
                "{version}"
            );
            assert_eq!(ir.operations[0].responses[0].description, None, "{version}");
        }
    }

    #[test]
    fn a_non_string_response_description_is_a_shape_error_in_every_version() {
        for version in ["3.0.4", "3.1.2", "3.2.0"] {
            let (_temp, ir, sink) = parse_value(&versioned_response_document(
                version,
                json!({ "description": 7 }),
            ));
            assert_eq!(
                codes_at(&sink, "/paths/~1r/get/responses/200"),
                [(CODE_SHAPE, Severity::Error)],
                "{version}"
            );
            assert_eq!(ir.operations[0].responses[0].description, None, "{version}");
        }
    }

    #[test]
    fn response_summary_is_read_in_3_2_and_reported_before_it() {
        let (_temp, ir, sink) = parse_value(&versioned_response_document(
            "3.2.0",
            json!({ "summary": "Short", "description": "Long" }),
        ));
        assert!(sink.as_slice().is_empty(), "{:#?}", sink.as_slice());
        let response = &ir.operations[0].responses[0];
        assert_eq!(response.summary.as_deref(), Some("Short"));
        assert_eq!(response.description.as_deref(), Some("Long"));

        let (_temp, ir, sink) = parse_value(&versioned_response_document(
            "3.2.0",
            json!({ "summary": ["Short"] }),
        ));
        assert_eq!(
            codes_at(&sink, "/paths/~1r/get/responses/200/summary"),
            [(CODE_SHAPE, Severity::Error)]
        );
        assert_eq!(ir.operations[0].responses[0].summary, None);

        for version in ["3.0.4", "3.1.2"] {
            let (_temp, ir, sink) = parse_value(&versioned_response_document(
                version,
                json!({ "summary": "Short", "description": "Long" }),
            ));
            assert_eq!(
                codes_at(&sink, "/paths/~1r/get/responses/200/summary"),
                [(CODE_UNSUPPORTED, Severity::Warning)],
                "{version}"
            );
            assert_eq!(ir.operations[0].responses[0].summary, None, "{version}");
        }
    }

    #[test]
    fn response_encoding_is_read_for_form_media_from_3_2_only() {
        let response = json!({
            "description": "ok",
            "content": {
                "multipart/form-data": {
                    "schema": { "type": "object" },
                    "encoding": { "photo": { "contentType": "image/png" } }
                },
                "application/x-www-form-urlencoded": {
                    "schema": { "type": "object" },
                    "encoding": { "tags": { "style": "form", "explode": false } }
                },
                "application/json": {
                    "schema": { "type": "object" },
                    "encoding": { "ignored": { "style": "form" } }
                }
            }
        });
        let encoded = |ir: &Ir, essence: &str| {
            ir.operations[0].responses[0]
                .media_types
                .iter()
                .find(|media| media.essence == essence)
                .expect("media type")
                .encodings
                .iter()
                .map(|(name, encoding)| (name.clone(), encoding.content_type.clone()))
                .collect::<Vec<_>>()
        };
        let (_temp, ir, sink) =
            parse_value(&versioned_response_document("3.2.0", response.clone()));
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        assert_eq!(
            encoded(&ir, "multipart/form-data"),
            [("photo".to_owned(), Some(vec!["image/png".to_owned()]))]
        );
        assert_eq!(
            encoded(&ir, "application/x-www-form-urlencoded"),
            [("tags".to_owned(), None)]
        );
        assert!(encoded(&ir, "application/json").is_empty());
        for version in ["3.0.4", "3.1.2"] {
            let (_temp, ir, _sink) =
                parse_value(&versioned_response_document(version, response.clone()));
            assert!(encoded(&ir, "multipart/form-data").is_empty(), "{version}");
            assert!(
                encoded(&ir, "application/x-www-form-urlencoded").is_empty(),
                "{version}"
            );
        }
    }

    #[test]
    fn a_3_2_server_url_may_name_each_variable_once() {
        let document = |version: &str, url: &str| {
            json!({
                "openapi": version,
                "servers": [{
                    "url": url,
                    "variables": {
                        "region": { "default": "eu" },
                        "zone": { "default": "a" }
                    }
                }],
                "paths": {}
            })
        };
        let codes = |version: &str, url: &str| {
            let (_temp, _ir, sink) = parse_value(&document(version, url));
            sink.as_slice()
                .iter()
                .map(|diagnostic| {
                    (
                        diagnostic.code,
                        diagnostic.severity,
                        diagnostic.json_pointer.as_deref().map(str::to_owned),
                    )
                })
                .collect::<Vec<_>>()
        };
        let repeated = "https://{region}.example.test/{zone}/{region}/{region}";
        assert_eq!(
            codes("3.2.0", repeated),
            [(
                CODE_SERVER_VAR_REPEATED,
                Severity::Error,
                Some("/servers/0/url".to_owned())
            )]
        );
        assert!(codes("3.2.0", "https://{region}.example.test/{zone}").is_empty());
        assert!(codes("3.2.0", "https://{region}.example.test/{").is_empty());
        assert!(codes("3.2.0", "https://{}.example.test/{}").is_empty());
        assert!(codes("3.1.1", repeated).is_empty());
    }

    #[test]
    fn a_discriminator_default_mapping_is_read_from_3_2_only() {
        let document = |version: &str, default_mapping: Value| {
            json!({
                "openapi": version,
                "paths": {},
                "components": { "schemas": {
                    "Pet": {
                        "oneOf": [{ "$ref": "#/components/schemas/Cat" }],
                        "discriminator": { "propertyName": "kind", "defaultMapping": default_mapping }
                    },
                    "Cat": { "type": "object" }
                } }
            })
        };
        let parsed = |version: &str, default_mapping: Value| {
            let (_temp, ir, sink) = parse_value(&document(version, default_mapping));
            // `Cat` comes last in the document, so the reverse walk meets a non-union first.
            let discriminator = ir
                .schemas
                .iter()
                .rev()
                .find_map(|schema| match &schema.schema {
                    SchemaNode::OneOf { discriminator, .. } => discriminator.as_deref(),
                    _ => None,
                })
                .expect("the oneOf carries a discriminator");
            (
                discriminator
                    .default_mapping
                    .as_ref()
                    .map(|target| target.value.clone()),
                codes_at(
                    &sink,
                    "/components/schemas/Pet/discriminator/defaultMapping",
                )
                .into_iter()
                .map(|(code, severity)| (code.to_owned(), severity))
                .collect::<Vec<_>>(),
            )
        };
        assert_eq!(
            parsed("3.2.0", json!("Cat")),
            (Some("Cat".to_owned()), Vec::new())
        );
        assert_eq!(
            parsed("3.2.0", json!(["Cat"])),
            (
                None,
                vec![(CODE_MAPPING_VALUE_SHAPE.to_owned(), Severity::Warning)]
            )
        );
        assert_eq!(
            parsed("3.1.1", json!("Cat")),
            (None, vec![(CODE_UNSUPPORTED.to_owned(), Severity::Warning)])
        );
    }

    fn method_document(version: &str, path_item: Value) -> Value {
        json!({ "openapi": version, "paths": { "/items": path_item } })
    }

    fn operation_methods(operations: &[Operation]) -> Vec<(&str, MethodKind, &str)> {
        operations
            .iter()
            .map(|operation| {
                (
                    operation.method.as_str(),
                    operation.method_kind.clone(),
                    operation.source.json_pointer.as_str(),
                )
            })
            .collect()
    }

    #[test]
    fn query_and_additional_operations_are_read_from_3_2() {
        let responses = json!({ "200": { "description": "ok" } });
        let (_temp, ir, sink) = parse_value(&method_document(
            "3.2.0",
            json!({
                "get": { "responses": responses },
                "query": { "responses": responses },
                "additionalOperations": {
                    "COPY": { "responses": responses },
                    "purge": { "responses": responses },
                    "X-PURGE": { "responses": responses },
                    "m~x": { "responses": responses }
                }
            }),
        ));
        assert!(sink.as_slice().is_empty(), "{:#?}", sink.as_slice());
        assert_eq!(
            operation_methods(&ir.operations),
            [
                (
                    "get",
                    MethodKind::Fixed(FixedMethod::Plain),
                    "/paths/~1items/get"
                ),
                (
                    "query",
                    MethodKind::Fixed(FixedMethod::Plain),
                    "/paths/~1items/query"
                ),
                (
                    "COPY",
                    MethodKind::Additional(AdditionalMethod::Plain),
                    "/paths/~1items/additionalOperations/COPY"
                ),
                (
                    "purge",
                    MethodKind::Additional(AdditionalMethod::Plain),
                    "/paths/~1items/additionalOperations/purge"
                ),
                (
                    "X-PURGE",
                    MethodKind::Additional(AdditionalMethod::Plain),
                    "/paths/~1items/additionalOperations/X-PURGE"
                ),
                (
                    "m~x",
                    MethodKind::Additional(AdditionalMethod::Plain),
                    "/paths/~1items/additionalOperations/m~0x"
                ),
            ]
        );
        assert_eq!(
            ir.operations
                .iter()
                .map(Operation::wire_method)
                .collect::<Vec<_>>(),
            ["GET", "QUERY", "COPY", "purge", "X-PURGE", "m~x"]
        );
    }

    #[test]
    fn query_and_additional_operations_are_reported_and_ignored_before_3_2() {
        let responses = json!({ "200": { "description": "ok" } });
        for version in ["3.0.4", "3.1.2"] {
            let (_temp, ir, sink) = parse_value(&method_document(
                version,
                json!({
                    "get": { "responses": responses },
                    "query": { "responses": responses },
                    "additionalOperations": { "COPY": { "responses": responses } }
                }),
            ));
            assert_eq!(
                codes_at(&sink, "/paths/~1items/query"),
                [(CODE_UNSUPPORTED, Severity::Warning)],
                "{version}"
            );
            assert_eq!(
                codes_at(&sink, "/paths/~1items/additionalOperations"),
                [(CODE_UNSUPPORTED, Severity::Warning)],
                "{version}"
            );
            assert_eq!(
                sink.as_slice().len(),
                2,
                "{version}: {:#?}",
                sink.as_slice()
            );
            assert_eq!(
                operation_methods(&ir.operations),
                [(
                    "get",
                    MethodKind::Fixed(FixedMethod::Plain),
                    "/paths/~1items/get"
                )],
                "{version}"
            );
        }
    }

    #[test]
    fn additional_operation_keys_openapi_forbids_are_refused() {
        let operation = json!({ "responses": { "200": { "description": "ok" } } });
        let (_temp, ir, sink) = parse_value(&method_document(
            "3.2.1",
            json!({
                "additionalOperations": {
                    "": operation,
                    "BAD KEY": operation,
                    "Post": operation,
                    "post": operation,
                    "QUERY": operation,
                    "PATCH": operation,
                    "TRACE": operation,
                    "connect": operation,
                    "Track": operation,
                    "patch": operation,
                    "query": operation,
                    "Query": operation,
                    "move": operation,
                    "MOVE": operation,
                    "LOCK": operation,
                    "BROKEN": [],
                    "REFD": { "$ref": "#/paths/~1items/additionalOperations/LOCK" }
                }
            }),
        ));
        let base = "/paths/~1items/additionalOperations";
        let messages = |key: &str| {
            sink.as_slice()
                .iter()
                .filter(|diagnostic| {
                    diagnostic.json_pointer.as_deref() == Some(&format!("{base}/{key}"))
                })
                .map(|diagnostic| (diagnostic.code, diagnostic.message.as_str()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            messages(""),
            [(
                CODE_ADDITIONAL_METHOD,
                "additionalOperations key '' is not an HTTP method token (RFC 9110 §9.1)"
            )]
        );
        assert_eq!(
            messages("BAD KEY"),
            [(
                CODE_ADDITIONAL_METHOD,
                "additionalOperations key 'BAD KEY' is not an HTTP method token (RFC 9110 §9.1)"
            )]
        );
        // Fetch uppercases `POST` in any spelling, so these keys are sent as the fixed method.
        for key in ["Post", "post"] {
            assert_eq!(
                messages(key),
                [(
                    CODE_ADDITIONAL_METHOD,
                    format!("additionalOperations key '{key}' is sent as 'POST', because Fetch uppercases that method; 'POST' is the method a fixed 'post' path item field defines, which OpenAPI 3.2 forbids here").as_str()
                )],
                "{key}"
            );
        }
        // Runtimes uppercase `QUERY` in any spelling, although Fetch does not, so these keys are sent as the fixed method too.
        for key in ["Query", "query"] {
            assert_eq!(
                messages(key),
                [(
                    CODE_ADDITIONAL_METHOD,
                    format!("additionalOperations key '{key}' is sent as 'QUERY', because runtimes uppercase that method; 'QUERY' is the method a fixed 'query' path item field defines, which OpenAPI 3.2 forbids here").as_str()
                )],
                "{key}"
            );
        }
        for (key, field) in [("QUERY", "query"), ("PATCH", "patch"), ("TRACE", "trace")] {
            assert_eq!(
                messages(key),
                [(
                    CODE_ADDITIONAL_METHOD,
                    format!("additionalOperations key '{key}' is the method a fixed '{field}' path item field defines, which OpenAPI 3.2 forbids here").as_str()
                )],
                "{key}"
            );
        }
        // Fetch refuses to send `CONNECT` and `TRACK`, `patch` is sent lowercase, so it is not the fixed method, and `move` and `MOVE` differ only by case, but OpenAPI 3.2 allows all of them, so each is an operation.
        for key in ["connect", "Track", "patch", "move", "MOVE"] {
            assert_eq!(messages(key), [], "{key}");
        }
        assert_eq!(
            codes_at(&sink, &format!("{base}/BROKEN")),
            [(CODE_SHAPE, Severity::Error)]
        );
        assert_eq!(
            codes_at(&sink, &format!("{base}/REFD")),
            [(CODE_OPERATION_REF, Severity::Error)]
        );
        assert!(
            sink.as_slice()
                .iter()
                .filter(|diagnostic| diagnostic.code == CODE_ADDITIONAL_METHOD)
                .all(|diagnostic| diagnostic.severity == Severity::Error)
        );
        let case_variant = || {
            MethodKind::Additional(AdditionalMethod::CaseVariant(vec![
                "MOVE".to_owned(),
                "move".to_owned(),
            ]))
        };
        assert_eq!(
            operation_methods(&ir.operations),
            [
                (
                    "connect",
                    MethodKind::Additional(AdditionalMethod::Plain),
                    "/paths/~1items/additionalOperations/connect"
                ),
                (
                    "Track",
                    MethodKind::Additional(AdditionalMethod::Plain),
                    "/paths/~1items/additionalOperations/Track"
                ),
                (
                    "patch",
                    MethodKind::Additional(AdditionalMethod::Plain),
                    "/paths/~1items/additionalOperations/patch"
                ),
                (
                    "move",
                    case_variant(),
                    "/paths/~1items/additionalOperations/move"
                ),
                (
                    "MOVE",
                    case_variant(),
                    "/paths/~1items/additionalOperations/MOVE"
                ),
                (
                    "LOCK",
                    MethodKind::Additional(AdditionalMethod::Plain),
                    "/paths/~1items/additionalOperations/LOCK"
                ),
            ]
        );
    }

    #[test]
    fn additional_methods_are_classified_among_every_method_their_path_item_declares() {
        let responses = json!({ "200": { "description": "ok" } });
        let (_temp, ir, sink) = parse_value(&json!({
            "openapi": "3.2.0",
            "paths": {
                "/items": {
                    "get": { "responses": responses },
                    "additionalOperations": {
                        "GET-": { "responses": responses },
                        "X-PURGE": { "responses": responses },
                        "X_PURGE": { "responses": responses },
                        "lock": { "responses": responses },
                        "Lock": { "responses": responses },
                        "m.copy": { "responses": responses }
                    }
                },
                "/other": {
                    "additionalOperations": { "X-PURGE": { "responses": responses } }
                }
            },
            "webhooks": {
                "audit": {
                    "additionalOperations": {
                        "A-": { "responses": responses },
                        "A_": { "responses": responses },
                        "method-41-2d": { "responses": responses }
                    }
                }
            }
        }));
        assert!(sink.as_slice().is_empty(), "{:#?}", sink.as_slice());
        let kinds = |operations: &[Operation]| {
            operations
                .iter()
                .map(|operation| (operation.method.clone(), operation.method_kind.clone()))
                .collect::<Vec<_>>()
        };
        let additional = |method: &str, classification: AdditionalMethod| {
            (method.to_owned(), MethodKind::Additional(classification))
        };
        let lock_group =
            || AdditionalMethod::CaseVariant(vec!["Lock".to_owned(), "lock".to_owned()]);
        assert_eq!(
            kinds(&ir.operations),
            [
                ("get".to_owned(), MethodKind::Fixed(FixedMethod::Plain)),
                additional("GET-", AdditionalMethod::SpelledOut),
                additional("X-PURGE", AdditionalMethod::SpelledOut),
                additional("X_PURGE", AdditionalMethod::SpelledOut),
                additional("lock", lock_group()),
                additional("Lock", lock_group()),
                additional("m.copy", AdditionalMethod::Plain),
                additional("X-PURGE", AdditionalMethod::Plain),
            ]
        );
        // `A-` spelled out is `Method412D`, the plain fragment of `method-41-2d`, so that key is spelled out in a second round.
        assert_eq!(
            kinds(&ir.webhooks[0].operations),
            [
                additional("A-", AdditionalMethod::SpelledOut),
                additional("A_", AdditionalMethod::SpelledOut),
                additional("method-41-2d", AdditionalMethod::SpelledOut),
            ]
        );
    }

    #[test]
    fn additional_operations_must_be_an_object() {
        let (_temp, ir, sink) = parse_value(&method_document(
            "3.2.0",
            json!({ "additionalOperations": ["COPY"] }),
        ));
        assert_eq!(
            codes_at(&sink, "/paths/~1items/additionalOperations"),
            [(CODE_SHAPE, Severity::Error)]
        );
        assert!(ir.operations.is_empty());
    }

    #[test]
    fn webhooks_and_callbacks_read_query_and_additional_operations() {
        let responses = json!({ "200": { "description": "ok" } });
        let (_temp, ir, sink) = parse_value(&json!({
            "openapi": "3.2.0",
            "paths": {
                "/subscribe": {
                    "post": {
                        "responses": responses,
                        "callbacks": {
                            "onEvent": {
                                "{$request.body#/url}": {
                                    "query": { "responses": responses },
                                    "additionalOperations": { "NOTIFY": { "responses": responses } }
                                }
                            }
                        }
                    }
                }
            },
            "webhooks": {
                "audit": {
                    "query": { "responses": responses },
                    "additionalOperations": { "PURGE": { "responses": responses } }
                }
            }
        }));
        assert!(sink.as_slice().is_empty(), "{:#?}", sink.as_slice());
        assert_eq!(
            operation_methods(&ir.webhooks[0].operations),
            [
                (
                    "query",
                    MethodKind::Fixed(FixedMethod::Plain),
                    "/webhooks/audit/query"
                ),
                (
                    "PURGE",
                    MethodKind::Additional(AdditionalMethod::Plain),
                    "/webhooks/audit/additionalOperations/PURGE"
                ),
            ]
        );
        assert_eq!(
            operation_methods(&ir.operations[0].callbacks[0].expressions[0].operations),
            [
                (
                    "query",
                    MethodKind::Fixed(FixedMethod::Plain),
                    "/paths/~1subscribe/post/callbacks/onEvent/{$request.body#~1url}/query"
                ),
                (
                    "NOTIFY",
                    MethodKind::Additional(AdditionalMethod::Plain),
                    "/paths/~1subscribe/post/callbacks/onEvent/{$request.body#~1url}/additionalOperations/NOTIFY"
                ),
            ]
        );
    }

    fn diagnostic_sites(sink: &DiagnosticSink) -> Vec<(&str, Severity, &str)> {
        sink.as_slice()
            .iter()
            .map(|diagnostic| {
                (
                    diagnostic.code,
                    diagnostic.severity,
                    diagnostic.json_pointer.as_deref().unwrap_or(""),
                )
            })
            .collect()
    }

    fn querystring_operation(version: &str, path_parameters: Value, parameters: Value) -> Value {
        method_document(
            version,
            json!({
                "parameters": path_parameters,
                "get": { "parameters": parameters, "responses": { "200": { "description": "ok" } } }
            }),
        )
    }

    #[test]
    fn querystring_parameters_are_read_from_3_2() {
        let (_temp, ir, sink) = parse_value(&querystring_operation(
            "3.2.0",
            json!([
                {
                    "name": "filter",
                    "in": "querystring",
                    "content": { "application/json": { "schema": { "type": "object" } } }
                }
            ]),
            json!([
                {
                    "name": "filter",
                    "in": "querystring",
                    "required": true,
                    "deprecated": true,
                    "description": "the whole query",
                    "content": {
                        "application/x-www-form-urlencoded": {
                            "schema": {
                                "type": "object",
                                "properties": { "tags": { "type": "array", "items": { "type": "string" } } }
                            },
                            "encoding": { "tags": { "explode": false } }
                        }
                    }
                },
                { "name": "session", "in": "cookie", "schema": { "type": "string" } }
            ]),
        ));
        assert!(sink.as_slice().is_empty(), "{:#?}", sink.as_slice());
        let operation = &ir.operations[0];
        let querystring = operation
            .querystring
            .as_ref()
            .expect("querystring parameter");
        assert_eq!(querystring.name, "filter");
        assert!(querystring.required);
        assert!(querystring.deprecated);
        assert_eq!(querystring.description.as_deref(), Some("the whole query"));
        assert_eq!(
            querystring.source.json_pointer,
            "/paths/~1items/get/parameters/0"
        );
        assert_eq!(
            querystring.media.essence,
            "application/x-www-form-urlencoded"
        );
        assert_eq!(
            querystring
                .media
                .encodings
                .iter()
                .map(|(name, encoding)| (name.as_str(), encoding.explode))
                .collect::<Vec<_>>(),
            [("tags", Some(false))]
        );
        assert_eq!(
            operation
                .parameters
                .iter()
                .map(|parameter| (parameter.name.as_str(), parameter.location))
                .collect::<Vec<_>>(),
            [("session", ParamLocation::Cookie)]
        );
    }

    #[test]
    fn path_item_querystring_reaches_operations_without_their_own() {
        let (_temp, ir, sink) = parse_value(&querystring_operation(
            "3.2.0",
            json!([
                {
                    "name": "selector",
                    "in": "querystring",
                    "content": { "text/plain": { "schema": { "type": "string" } } }
                }
            ]),
            json!([]),
        ));
        assert!(sink.as_slice().is_empty(), "{:#?}", sink.as_slice());
        let querystring = ir.operations[0]
            .querystring
            .as_ref()
            .expect("inherited querystring");
        assert_eq!(
            (querystring.name.as_str(), querystring.media.full.as_str()),
            ("selector", "text/plain")
        );
        assert_eq!(
            querystring.source.json_pointer,
            "/paths/~1items/parameters/0"
        );
    }

    #[test]
    fn querystring_is_refused_before_3_2() {
        for version in ["3.0.3", "3.1.1"] {
            let (_temp, ir, sink) = parse_value(&querystring_operation(
                version,
                json!([]),
                json!([
                    {
                        "name": "filter",
                        "in": "querystring",
                        "content": { "application/json": { "schema": { "type": "object" } } }
                    }
                ]),
            ));
            assert_eq!(
                diagnostic_sites(&sink),
                [(
                    CODE_SHAPE,
                    Severity::Error,
                    "/paths/~1items/get/parameters/0"
                )],
                "{version}"
            );
            assert!(ir.operations[0].querystring.is_none());
        }
    }

    #[test]
    fn querystring_shape_violations_are_errors() {
        let (_temp, ir, sink) = parse_value(&querystring_operation(
            "3.2.0",
            json!([]),
            json!([
                {
                    "name": "styled",
                    "in": "querystring",
                    "style": "form",
                    "explode": true,
                    "allowReserved": true,
                    "schema": { "type": "string" },
                    "content": { "text/plain": { "schema": { "type": "string" } } }
                },
                { "name": "bare", "in": "querystring" },
                {
                    "name": "two",
                    "in": "querystring",
                    "content": {
                        "text/plain": { "schema": { "type": "string" } },
                        "application/json": {}
                    }
                },
                { "name": "empty", "in": "querystring", "content": {} }
            ]),
        ));
        let base = "/paths/~1items/get/parameters";
        assert_eq!(
            diagnostic_sites(&sink),
            [
                (
                    CODE_QUERYSTRING_SHAPE,
                    Severity::Error,
                    format!("{base}/0/style").as_str()
                ),
                (
                    CODE_QUERYSTRING_SHAPE,
                    Severity::Error,
                    format!("{base}/0/explode").as_str()
                ),
                (
                    CODE_QUERYSTRING_SHAPE,
                    Severity::Error,
                    format!("{base}/0/allowReserved").as_str()
                ),
                (
                    CODE_QUERYSTRING_SHAPE,
                    Severity::Error,
                    format!("{base}/0/schema").as_str()
                ),
                (
                    CODE_QUERYSTRING_SHAPE,
                    Severity::Error,
                    format!("{base}/1").as_str()
                ),
                (
                    CODE_QUERYSTRING_SHAPE,
                    Severity::Error,
                    format!("{base}/2/content").as_str()
                ),
                (
                    CODE_QUERYSTRING_SHAPE,
                    Severity::Error,
                    format!("{base}/3/content").as_str()
                ),
            ]
        );
        assert!(ir.operations[0].querystring.is_none());
    }

    #[test]
    fn querystring_conflicts_are_errors() {
        let text = json!({ "text/plain": { "schema": { "type": "string" } } });
        let (_temp, ir, sink) = parse_value(&querystring_operation(
            "3.2.0",
            json!([{ "name": "inherited", "in": "querystring", "content": text }]),
            json!([{ "name": "declared", "in": "querystring", "content": text }]),
        ));
        assert_eq!(
            diagnostic_sites(&sink),
            [(
                CODE_QUERYSTRING_CONFLICT,
                Severity::Error,
                "/paths/~1items/get/parameters/0"
            )]
        );
        assert!(ir.operations[0].querystring.is_none());

        let (_temp, ir, sink) = parse_value(&querystring_operation(
            "3.2.0",
            json!([{ "name": "page", "in": "query", "schema": { "type": "integer" } }]),
            json!([{ "name": "declared", "in": "querystring", "content": text }]),
        ));
        assert_eq!(
            diagnostic_sites(&sink),
            [(
                CODE_QUERYSTRING_CONFLICT,
                Severity::Error,
                "/paths/~1items/parameters/0"
            )]
        );
        assert!(ir.operations[0].querystring.is_none());
    }

    #[test]
    fn cookie_style_is_read_for_3_2_parameters_only() {
        let cookie = json!([
            { "name": "color", "in": "cookie", "style": "cookie", "schema": { "type": "string" } }
        ]);
        let (_temp, ir, sink) =
            parse_value(&querystring_operation("3.2.0", json!([]), cookie.clone()));
        assert!(sink.as_slice().is_empty(), "{:#?}", sink.as_slice());
        assert_eq!(
            ir.operations[0].parameters[0].style,
            Some(ParamStyle::Cookie)
        );

        let (_temp, ir, sink) = parse_value(&querystring_operation("3.1.1", json!([]), cookie));
        assert_eq!(
            diagnostic_sites(&sink),
            [(
                CODE_SHAPE,
                Severity::Error,
                "/paths/~1items/get/parameters/0/style"
            )]
        );
        assert_eq!(ir.operations[0].parameters[0].style, None);

        let (_temp, _ir, sink) = parse_value(&method_document(
            "3.2.0",
            json!({
                "post": {
                    "requestBody": {
                        "content": {
                            "application/x-www-form-urlencoded": {
                                "schema": { "type": "object", "properties": { "color": { "type": "string" } } },
                                "encoding": { "color": { "style": "cookie" } }
                            }
                        }
                    },
                    "responses": { "200": { "description": "ok" } }
                }
            }),
        ));
        assert_eq!(
            diagnostic_sites(&sink),
            [(
                CODE_SHAPE,
                Severity::Error,
                "/paths/~1items/post/requestBody/content/application~1x-www-form-urlencoded/encoding/color/style"
            )]
        );
    }

    fn sites_and_messages(sink: &DiagnosticSink) -> Vec<(&str, Severity, &str, &str)> {
        sink.as_slice()
            .iter()
            .map(|diagnostic| {
                (
                    diagnostic.code,
                    diagnostic.severity,
                    diagnostic.json_pointer.as_deref().unwrap_or(""),
                    diagnostic.message.as_str(),
                )
            })
            .collect()
    }

    /// A compact rendering of a schema node: its variant and the pointer it was read from.
    fn schema_shape(schema: &SchemaNode) -> String {
        let kind = match schema {
            SchemaNode::Ref { target, .. } => format!("ref {}", target.json_pointer),
            SchemaNode::Primitive { ty, .. } => format!("{ty:?}"),
            // Every other variant is named by the first word of its debug form, lowercased.
            other => format!("{other:?}")
                .split(' ')
                .next()
                .unwrap_or_default()
                .to_lowercase(),
        };
        format!("{kind} @{}", schema.meta().source.json_pointer)
    }

    /// A compact rendering of a media type's framing, with the envelope of server-sent events whose `data` is JSON.
    fn sequence_shape(sequence: Option<&Sequence>) -> String {
        match sequence {
            None => "none".to_owned(),
            Some(Sequence::JsonLines) => "json-lines".to_owned(),
            Some(Sequence::JsonSeq) => "json-seq".to_owned(),
            Some(Sequence::Multipart) => "multipart".to_owned(),
            Some(Sequence::EventStream(SseData::Text)) => "sse text".to_owned(),
            Some(Sequence::EventStream(SseData::Json { envelope })) => {
                format!("sse json, envelope {}", schema_shape(envelope))
            }
        }
    }

    fn streamed_response_document(version: &str, content: Value, schemas: Value) -> Value {
        json!({
            "openapi": version,
            "paths": {
                "/events": { "get": { "responses": { "200": { "description": "ok", "content": content } } } }
            },
            "components": { "schemas": schemas }
        })
    }

    type Owned = (String, Severity, String, String);

    /// `(framing, schema shape, schema_present)` of the one response media type, with every diagnostic.
    fn streamed_response(
        version: &str,
        content: Value,
        schemas: Value,
    ) -> ((String, String, bool), Vec<Owned>) {
        let (_temp, ir, sink) = parse_value(&streamed_response_document(version, content, schemas));
        let media = &ir.operations[0].responses[0].media_types[0];
        (
            (
                sequence_shape(media.sequence.as_ref()),
                schema_shape(&media.schema),
                media.schema_present,
            ),
            sites_and_messages(&sink)
                .into_iter()
                .map(|(code, severity, pointer, message)| {
                    (
                        code.to_owned(),
                        severity,
                        pointer.to_owned(),
                        message.to_owned(),
                    )
                })
                .collect(),
        )
    }

    fn owned(code: &str, pointer: &str, message: &str) -> Owned {
        (
            code.to_owned(),
            Severity::Warning,
            pointer.to_owned(),
            message.to_owned(),
        )
    }

    const EVENTS: &str = "/paths/~1events/get/responses/200/content";

    #[test]
    fn media_type_references_resolve_in_3_2() {
        let (_temp, ir, sink) = parse_value(&json!({
            "openapi": "3.2.0",
            "paths": {
                "/pets": {
                    "post": {
                        "parameters": [
                            {
                                "name": "filter",
                                "in": "query",
                                "content": { "application/json": { "$ref": "#/components/mediaTypes/PetJson" } }
                            }
                        ],
                        "requestBody": {
                            "content": {
                                "multipart/form-data": { "$ref": "#/components/mediaTypes/Upload" }
                            }
                        },
                        "responses": {
                            "200": {
                                "description": "ok",
                                "headers": {
                                    "X-Pet": {
                                        "content": { "application/json": { "$ref": "#/components/mediaTypes/PetJson" } }
                                    }
                                },
                                "content": {
                                    "application/json": {
                                        "$ref": "#/components/mediaTypes/Chained",
                                        "description": "a Reference Object sibling"
                                    },
                                    "application/octet-stream": { "$ref": "#/components/mediaTypes/Bytes" }
                                }
                            }
                        }
                    }
                }
            },
            "components": {
                "schemas": { "Pet": { "type": "object" } },
                "mediaTypes": {
                    "PetJson": {
                        "schema": { "$ref": "#/components/schemas/Pet" },
                        "example": { "name": "Rex" }
                    },
                    "Chained": { "$ref": "#/components/mediaTypes/PetJson" },
                    "Upload": {
                        "schema": { "type": "object", "properties": { "photo": { "type": "string" } } },
                        "encoding": { "photo": { "contentType": "image/png" } }
                    },
                    "Bytes": { "x-oasts-streaming": true }
                }
            }
        }));
        assert!(sink.as_slice().is_empty(), "{:#?}", sink.as_slice());
        let operation = &ir.operations[0];

        let parameter = &operation.parameters[0];
        assert_eq!(
            parameter.content_media_type.as_deref(),
            Some("application/json")
        );
        assert_eq!(
            schema_shape(&parameter.schema),
            "ref /components/schemas/Pet @/components/mediaTypes/PetJson/schema"
        );

        let body = &operation
            .request_body
            .as_ref()
            .expect("request body")
            .media_types[0];
        assert_eq!(
            body.source.json_pointer,
            "/paths/~1pets/post/requestBody/content/multipart~1form-data"
        );
        assert_eq!(
            schema_shape(&body.schema),
            "object @/components/mediaTypes/Upload/schema"
        );
        assert_eq!(
            body.encodings
                .iter()
                .map(|(name, encoding)| (
                    name.as_str(),
                    encoding.content_type.clone(),
                    encoding.source.json_pointer.as_str()
                ))
                .collect::<Vec<_>>(),
            [(
                "photo",
                Some(vec!["image/png".to_owned()]),
                "/components/mediaTypes/Upload/encoding/photo"
            )]
        );

        let response = &operation.responses[0];
        let (_, header) = &response.headers[0];
        assert_eq!(
            header.content_media_type.as_deref(),
            Some("application/json")
        );
        assert_eq!(
            schema_shape(&header.schema),
            "ref /components/schemas/Pet @/components/mediaTypes/PetJson/schema"
        );
        let chained = &response.media_types[0];
        assert_eq!(
            chained.source.json_pointer,
            "/paths/~1pets/post/responses/200/content/application~1json"
        );
        assert_eq!(
            schema_shape(&chained.schema),
            "ref /components/schemas/Pet @/components/mediaTypes/PetJson/schema"
        );
        assert!(chained.schema_present);
        assert_eq!(
            chained.examples,
            [(
                "example".to_owned(),
                ExampleValue::Data(json!({ "name": "Rex" }))
            )]
        );
        assert!(!chained.streaming_marked);
        let bytes = &response.media_types[1];
        assert!(bytes.streaming_marked);
        assert!(!bytes.schema_present);
        assert_eq!(
            schema_shape(&bytes.schema),
            "any @/components/mediaTypes/Bytes/schema"
        );
    }

    /// Loads a document without asserting the load succeeded, for references the loader itself refuses.
    fn load_diagnostics(document: &Value) -> (bool, DiagnosticSink) {
        let temp = TempDir::new().expect("temp directory");
        std::fs::write(
            temp.path().join("oasts.json"),
            serde_json::to_vec(&json!({
                "schemaVersion": 1,
                "input": { "path": "openapi.json" },
                "output": "generated"
            }))
            .expect("config json"),
        )
        .expect("write config");
        std::fs::write(
            temp.path().join("openapi.json"),
            serde_json::to_vec(document).expect("document json"),
        )
        .expect("write document");
        let resolved =
            load_single(Some(Path::new("oasts.json")), temp.path()).expect("resolved config");
        let mut sink = DiagnosticSink::new();
        let loaded = load_graph(&resolved, &mut InputRecorder::off(), &mut sink).is_some();
        (loaded, sink)
    }

    #[test]
    fn an_unresolvable_media_type_reference_is_diagnosed() {
        let (loaded, sink) = load_diagnostics(&streamed_response_document(
            "3.2.0",
            json!({ "application/json": { "$ref": "#/components/mediaTypes/Missing" } }),
            json!({}),
        ));
        assert!(!loaded);
        assert_eq!(
            diagnostic_sites(&sink),
            [(
                "OASTS2005",
                Severity::Error,
                "/components/mediaTypes/Missing"
            )]
        );
    }

    #[test]
    fn a_media_type_referenced_from_several_places_reports_each_diagnostic_once() {
        let operation = |operation_id: &str| {
            json!({
                "operationId": operation_id,
                "parameters": [
                    { "name": "q", "in": "query", "content": { "application/json": { "$ref": "#/components/mediaTypes/Query" } } }
                ],
                "responses": { "200": { "description": "ok", "content": {
                    "application/jsonl": { "$ref": "#/components/mediaTypes/Feed" },
                    "application/json": { "$ref": "#/components/mediaTypes/Body" }
                } } }
            })
        };
        let (_temp, _ir, sink) = parse_value(&json!({
            "openapi": "3.2.0",
            "paths": {
                "/a": { "get": operation("getA") },
                "/b": { "get": operation("getB") }
            },
            "components": { "mediaTypes": {
                "Feed": { "schema": { "type": "object" } },
                "Body": { "schema": 5 },
                "Query": { "schema": 5 }
            } }
        }));
        assert_eq!(
            diagnostic_sites(&sink),
            [
                (
                    "OASTS2201",
                    Severity::Warning,
                    "/components/mediaTypes/Query/schema"
                ),
                (
                    "OASTS2118",
                    Severity::Warning,
                    "/components/mediaTypes/Feed/schema"
                ),
                (
                    "OASTS2201",
                    Severity::Warning,
                    "/components/mediaTypes/Body/schema"
                )
            ]
        );
    }

    #[test]
    fn a_cyclic_media_type_reference_is_diagnosed() {
        let (loaded, sink) = load_diagnostics(&json!({
            "openapi": "3.2.0",
            "paths": {
                "/events": { "get": {
                    "responses": { "200": { "description": "ok", "content": {
                        "application/json": { "$ref": "#/components/mediaTypes/A" }
                    } } }
                } }
            },
            "components": { "mediaTypes": {
                "A": { "$ref": "#/components/mediaTypes/B" },
                "B": { "$ref": "#/components/mediaTypes/A" }
            } }
        }));
        assert!(!loaded);
        assert_eq!(
            diagnostic_sites(&sink),
            [("OASTS2006", Severity::Error, "/components/mediaTypes/A")]
        );
    }

    #[test]
    fn media_type_references_are_refused_before_3_2() {
        for version in ["3.0.3", "3.1.1"] {
            let (_temp, ir, sink) = parse_value(&json!({
                "openapi": version,
                "paths": {
                    "/pets": { "get": {
                        "parameters": [
                            { "name": "q", "in": "query", "content": { "application/json": { "$ref": "#/components/schemas/Pet" } } }
                        ],
                        "responses": { "200": { "description": "ok", "content": {
                            "application/json": { "$ref": "#/components/schemas/Pet" }
                        } } }
                    } }
                },
                "components": { "schemas": { "Pet": { "type": "object" } } }
            }));
            let message = "a Reference Object as a Media Type Object requires OpenAPI 3.2; its '$ref' is ignored";
            assert_eq!(
                sites_and_messages(&sink),
                [
                    (
                        CODE_UNSUPPORTED,
                        Severity::Warning,
                        "/paths/~1pets/get/parameters/0/content/application~1json",
                        message
                    ),
                    (
                        CODE_UNSUPPORTED,
                        Severity::Warning,
                        "/paths/~1pets/get/responses/200/content/application~1json",
                        message
                    ),
                ],
                "{version}"
            );
            let operation = &ir.operations[0];
            let parameter = &operation.parameters[0];
            assert_eq!(
                (
                    parameter.content_media_type.as_deref(),
                    schema_shape(&parameter.schema)
                ),
                (
                    Some("application/json"),
                    "any @/paths/~1pets/get/parameters/0/content/application~1json/schema"
                        .to_owned()
                ),
                "{version}"
            );
            let media = &operation.responses[0].media_types[0];
            assert_eq!(
                (
                    media.full.as_str(),
                    schema_shape(&media.schema),
                    media.schema_present
                ),
                (
                    "application/json",
                    "any @/paths/~1pets/get/responses/200/content/application~1json/schema"
                        .to_owned(),
                    false
                ),
                "{version}"
            );
        }
    }

    #[test]
    fn item_schema_is_refused_before_3_2() {
        for version in ["3.0.3", "3.1.1"] {
            let (actual, diagnostics) = streamed_response(
                version,
                json!({
                    "application/jsonl": {
                        "itemSchema": { "type": "string" },
                        "schema": { "type": "array", "items": { "type": "integer" } }
                    }
                }),
                json!({}),
            );
            assert_eq!(
                diagnostics,
                [owned(
                    CODE_UNSUPPORTED,
                    &format!("{EVENTS}/application~1jsonl/itemSchema"),
                    "media type 'itemSchema' requires OpenAPI 3.2 and is ignored"
                )],
                "{version}"
            );
            assert_eq!(
                actual,
                (
                    "none".to_owned(),
                    format!("array @{EVENTS}/application~1jsonl/schema"),
                    true
                ),
                "{version}"
            );
        }
    }

    #[test]
    fn sequential_media_keeps_its_meaning_before_3_2() {
        for version in ["3.0.3", "3.1.1"] {
            for (essence, schema, expected) in [
                (
                    "application/jsonl",
                    json!({ "type": "array", "items": { "type": "string" } }),
                    "array",
                ),
                ("text/event-stream", json!({ "type": "object" }), "object"),
            ] {
                let (actual, diagnostics) =
                    streamed_response(version, json!({ essence: { "schema": schema } }), json!({}));
                assert!(
                    diagnostics.is_empty(),
                    "{version} {essence}: {diagnostics:#?}"
                );
                assert_eq!(
                    actual,
                    (
                        "none".to_owned(),
                        format!("{expected} @{EVENTS}/{}/schema", essence.replace('/', "~1")),
                        true
                    ),
                    "{version} {essence}"
                );
            }
        }
    }

    #[test]
    fn json_sequences_take_their_item_schema_from_item_schema_or_array_items() {
        let schemas = json!({
            "Event": { "type": "object" },
            "Events": { "type": "array", "items": { "$ref": "#/components/schemas/Event" } },
            "Untyped": { "type": ["array", "null"] }
        });
        for (essence, media, expected) in [
            (
                "application/jsonl",
                json!({ "itemSchema": { "type": "string" } }),
                (
                    "json-lines",
                    format!("String @{EVENTS}/application~1jsonl/itemSchema"),
                    true,
                ),
            ),
            (
                "application/x-ndjson",
                json!({ "schema": { "type": "array", "items": { "type": "integer" } } }),
                (
                    "json-lines",
                    format!("Integer @{EVENTS}/application~1x-ndjson/schema/items"),
                    true,
                ),
            ),
            (
                "application/x-ndjson",
                json!({ "schema": { "$ref": "#/components/schemas/Events" } }),
                (
                    "json-lines",
                    "ref /components/schemas/Event @/components/schemas/Events/items".to_owned(),
                    true,
                ),
            ),
            (
                "application/x-ndjson",
                json!({ "schema": { "$ref": "#/components/schemas/Events", "maxItems": 10 } }),
                (
                    "json-lines",
                    "ref /components/schemas/Event @/components/schemas/Events/items".to_owned(),
                    true,
                ),
            ),
            (
                "application/json-seq",
                json!({ "schema": { "items": { "type": "boolean" } } }),
                (
                    "json-seq",
                    format!("Boolean @{EVENTS}/application~1json-seq/schema/items"),
                    true,
                ),
            ),
            (
                "application/geo+json-seq",
                json!({ "schema": { "$ref": "#/components/schemas/Untyped" } }),
                (
                    "json-seq",
                    format!("any @{EVENTS}/application~1geo+json-seq/schema"),
                    false,
                ),
            ),
            (
                "application/jsonl",
                json!({ "schema": { "type": "array", "prefixItems": [{ "type": "string" }], "items": { "type": "integer" } } }),
                (
                    "json-lines",
                    format!("any @{EVENTS}/application~1jsonl/schema"),
                    false,
                ),
            ),
            (
                "application/jsonl",
                json!({}),
                (
                    "json-lines",
                    format!("any @{EVENTS}/application~1jsonl/schema"),
                    false,
                ),
            ),
            (
                "application/jsonl",
                json!({ "schema": true }),
                (
                    "json-lines",
                    format!("any @{EVENTS}/application~1jsonl/schema"),
                    false,
                ),
            ),
            (
                "application/jsonl",
                json!({ "schema": {} }),
                (
                    "json-lines",
                    format!("any @{EVENTS}/application~1jsonl/schema"),
                    false,
                ),
            ),
        ] {
            let (actual, diagnostics) =
                streamed_response("3.2.0", json!({ essence: media.clone() }), schemas.clone());
            assert!(
                diagnostics.is_empty(),
                "{essence} {media}: {diagnostics:#?}"
            );
            assert_eq!(
                actual,
                (expected.0.to_owned(), expected.1, expected.2),
                "{essence} {media}"
            );
        }
    }

    #[test]
    fn a_marked_json_lines_media_stays_marked() {
        let (_temp, ir, sink) = parse_value(&streamed_response_document(
            "3.2.0",
            json!({ "application/jsonl": { "x-oasts-streaming": true, "itemSchema": { "type": "string" } } }),
            json!({}),
        ));
        assert!(sink.as_slice().is_empty(), "{:#?}", sink.as_slice());
        let media = &ir.operations[0].responses[0].media_types[0];
        assert_eq!(
            (
                sequence_shape(media.sequence.as_ref()),
                media.streaming_marked,
                schema_shape(&media.schema)
            ),
            (
                "json-lines".to_owned(),
                true,
                format!("String @{EVENTS}/application~1jsonl/itemSchema")
            )
        );
    }

    #[test]
    fn a_non_array_schema_on_a_sequential_media_leaves_items_untyped() {
        for (essence, schema, framing) in [
            (
                "text/event-stream",
                json!({ "type": "object", "properties": { "data": { "type": "string" } } }),
                "sse text",
            ),
            (
                "application/jsonl",
                json!({ "type": "string" }),
                "json-lines",
            ),
            (
                "application/jsonl",
                json!({ "$ref": "#/components/schemas/Events", "type": "object" }),
                "json-lines",
            ),
            ("application/jsonl", json!(false), "json-lines"),
        ] {
            let escaped = essence.replace('/', "~1");
            let (actual, diagnostics) = streamed_response(
                "3.2.0",
                json!({ essence: { "schema": schema.clone() } }),
                json!({ "Events": { "type": "array", "items": { "type": "string" } } }),
            );
            assert_eq!(
                diagnostics,
                [owned(
                    CODE_SEQUENCE_SCHEMA_NOT_ARRAY,
                    &format!("{EVENTS}/{escaped}/schema"),
                    &format!(
                        "in OpenAPI 3.2, 'schema' on sequential media '{essence}' describes the whole sequence as an array, and this schema is not an array schema, so each item is untyped; declare 'itemSchema' to type each item"
                    )
                )],
                "{essence} {schema}"
            );
            assert_eq!(
                actual,
                (
                    framing.to_owned(),
                    format!("any @{EVENTS}/{escaped}/schema"),
                    false
                ),
                "{essence} {schema}"
            );
        }
    }

    #[test]
    fn a_sequential_schema_referring_to_a_value_that_is_not_a_schema_is_reported() {
        let (actual, diagnostics) = streamed_response(
            "3.2.0",
            json!({ "application/jsonl": { "schema": { "$ref": "#/openapi" } } }),
            json!({}),
        );
        assert_eq!(
            diagnostics,
            [owned(
                "OASTS2118",
                &format!("{EVENTS}/application~1jsonl/schema"),
                "in OpenAPI 3.2, 'schema' on sequential media 'application/jsonl' describes the whole sequence as an array, and this schema is not an array schema, so each item is untyped; declare 'itemSchema' to type each item"
            )]
        );
        assert_eq!(
            actual,
            (
                "json-lines".to_owned(),
                format!("any @{EVENTS}/application~1jsonl/schema"),
                false
            )
        );
    }

    #[test]
    fn a_sequential_schema_that_is_not_a_schema_is_reported_once() {
        for schema in [json!(5), json!("array")] {
            let (actual, diagnostics) = streamed_response(
                "3.2.0",
                json!({ "application/jsonl": { "schema": schema.clone() } }),
                json!({}),
            );
            assert_eq!(
                diagnostics,
                [owned(
                    "OASTS2201",
                    &format!("{EVENTS}/application~1jsonl/schema"),
                    "unsupported schema construct: schema must be an object or a boolean schema (OpenAPI 3.1 or later); using unknown"
                )],
                "{schema}"
            );
            assert_eq!(
                actual,
                (
                    "json-lines".to_owned(),
                    format!("any @{EVENTS}/application~1jsonl/schema"),
                    false
                ),
                "{schema}"
            );
        }
    }

    #[test]
    fn item_schema_wins_over_schema_whose_diagnostics_still_stand() {
        let (actual, diagnostics) = streamed_response(
            "3.2.0",
            json!({ "application/jsonl": {
                "itemSchema": { "type": "string" },
                "schema": { "type": "object", "propertyNames": { "pattern": "^a" } }
            } }),
            json!({}),
        );
        assert_eq!(
            diagnostics,
            [owned(
                CODE_UNAPPLIED_NARROWING,
                &format!("{EVENTS}/application~1jsonl/schema/propertyNames"),
                "schema keyword 'propertyNames' narrows validation but its constraint is not applied to the emitted type; the validators artifact enforces it instead"
            )]
        );
        assert_eq!(
            actual,
            (
                "json-lines".to_owned(),
                format!("String @{EVENTS}/application~1jsonl/itemSchema"),
                true
            )
        );
    }

    #[test]
    fn array_items_diagnostics_are_reported_once() {
        let narrowed = json!({ "type": "object", "propertyNames": { "pattern": "^a" } });
        for (media, schemas, pointer) in [
            (
                json!({ "schema": { "type": "array", "items": narrowed.clone() } }),
                json!({}),
                format!("{EVENTS}/application~1jsonl/schema/items/propertyNames"),
            ),
            (
                json!({ "schema": { "$ref": "#/components/schemas/Events" } }),
                json!({ "Events": { "type": "array", "items": narrowed.clone() } }),
                "/components/schemas/Events/items/propertyNames".to_owned(),
            ),
            (
                json!({ "schema": { "$ref": "#/components/schemas/Events/$defs/list" } }),
                json!({ "Events": { "$defs": { "list": { "type": "array", "items": narrowed.clone() } } } }),
                "/components/schemas/Events/$defs/list/items/propertyNames".to_owned(),
            ),
        ] {
            let ((_, shape, _), diagnostics) = streamed_response(
                "3.2.0",
                json!({ "application/jsonl": media.clone() }),
                schemas,
            );
            assert_eq!(
                diagnostics
                    .iter()
                    .map(|(code, _, pointer, _)| (code.as_str(), pointer.as_str()))
                    .collect::<Vec<_>>(),
                [(CODE_UNAPPLIED_NARROWING, pointer.as_str())],
                "{media}"
            );
            assert_eq!(
                shape,
                format!("object @{}", pointer.trim_end_matches("/propertyNames")),
                "{media}"
            );
        }
    }

    #[test]
    fn server_sent_events_read_data_as_json_only_when_declared() {
        let schemas = json!({
            "Payload": { "type": "object" },
            "Event": {
                "type": "object",
                "properties": {
                    "data": {
                        "type": "string",
                        "contentMediaType": "application/json",
                        "contentSchema": { "$ref": "#/components/schemas/Payload" }
                    }
                }
            },
            "EventAlias": { "$ref": "#/components/schemas/Event" }
        });
        let sse = format!("{EVENTS}/text~1event-stream");
        let event_with = |data: Value| json!({ "type": "object", "properties": { "data": data, "id": { "type": "string" } } });
        let inline_envelope = format!("sse json, envelope object @{sse}/itemSchema");
        for (media, expected) in [
            (
                json!({ "itemSchema": event_with(json!({
                    "type": "string",
                    "contentMediaType": "application/json",
                    "contentSchema": { "type": "integer" }
                })) }),
                (
                    inline_envelope.clone(),
                    format!("Integer @{sse}/itemSchema/properties/data/contentSchema"),
                    true,
                ),
            ),
            (
                json!({ "itemSchema": event_with(json!({
                    "type": "string",
                    "contentMediaType": "Application/Problem+JSON; charset=utf-8",
                    "contentSchema": { "type": "boolean" }
                })) }),
                (
                    inline_envelope.clone(),
                    format!("Boolean @{sse}/itemSchema/properties/data/contentSchema"),
                    true,
                ),
            ),
            (
                json!({ "itemSchema": event_with(json!({
                    "type": "string",
                    "contentMediaType": "application/json"
                })) }),
                (inline_envelope.clone(), format!("any @{sse}/schema"), false),
            ),
            (
                json!({ "itemSchema": event_with(json!({
                    "type": "string",
                    "contentMediaType": "application/json",
                    "contentEncoding": "base64",
                    "contentSchema": { "type": "integer" }
                })) }),
                ("sse text".to_owned(), format!("object @{sse}/itemSchema"), true),
            ),
            (
                json!({ "itemSchema": event_with(json!({
                    "type": "string",
                    "contentMediaType": "text/plain",
                    "contentSchema": { "type": "integer" }
                })) }),
                ("sse text".to_owned(), format!("object @{sse}/itemSchema"), true),
            ),
            (
                json!({ "itemSchema": event_with(json!({ "type": "string" })) }),
                ("sse text".to_owned(), format!("object @{sse}/itemSchema"), true),
            ),
            (
                json!({ "itemSchema": { "type": "object" } }),
                ("sse text".to_owned(), format!("object @{sse}/itemSchema"), true),
            ),
            (
                json!({ "itemSchema": { "$ref": "#/components/schemas/EventAlias" } }),
                (
                    format!("sse json, envelope ref /components/schemas/EventAlias @{sse}/itemSchema"),
                    "ref /components/schemas/Payload @/components/schemas/Event/properties/data/contentSchema".to_owned(),
                    true,
                ),
            ),
            (
                json!({ "schema": { "type": "array", "items": { "$ref": "#/components/schemas/Event" } } }),
                (
                    format!("sse json, envelope ref /components/schemas/Event @{sse}/schema/items"),
                    "ref /components/schemas/Payload @/components/schemas/Event/properties/data/contentSchema".to_owned(),
                    true,
                ),
            ),
            (
                json!({ "schema": { "type": "array", "items": { "type": "object" } } }),
                ("sse text".to_owned(), format!("object @{sse}/schema/items"), true),
            ),
            (
                json!({}),
                ("sse text".to_owned(), format!("any @{sse}/schema"), false),
            ),
        ] {
            let (actual, diagnostics) = streamed_response(
                "3.2.0",
                json!({ "text/event-stream": media.clone() }),
                schemas.clone(),
            );
            assert!(diagnostics.is_empty(), "{media}: {diagnostics:#?}");
            assert_eq!(actual, expected, "{media}");
        }
    }

    #[test]
    fn item_schema_on_a_media_type_that_is_not_sequential_is_ignored() {
        let (actual, diagnostics) = streamed_response(
            "3.2.0",
            json!({ "application/json": { "itemSchema": { "type": "string" }, "schema": { "type": "object" } } }),
            json!({}),
        );
        assert_eq!(
            diagnostics,
            [owned(
                CODE_ITEM_SCHEMA_IGNORED,
                &format!("{EVENTS}/application~1json/itemSchema"),
                "'itemSchema' is not supported on 'application/json' and is ignored"
            )]
        );
        assert_eq!(
            actual,
            (
                "none".to_owned(),
                format!("object @{EVENTS}/application~1json/schema"),
                true
            )
        );
    }

    #[test]
    fn a_multipart_item_schema_types_each_part_whatever_the_schema_beside_it() {
        // §4.14.3.1.1 applies `itemSchema` to each item, so an object `schema` beside it does not turn the stream back into one decoded object; that schema is still parsed for its own diagnostics.
        for essence in [
            "multipart/mixed",
            "multipart/form-data",
            "multipart/byteranges",
        ] {
            let escaped = essence.replace('/', "~1");
            let (actual, diagnostics) = streamed_response(
                "3.2.0",
                json!({ essence: {
                    "itemSchema": { "type": "string" },
                    "schema": { "type": "object", "properties": { "n": { "type": "number", "multipleOf": 0 } } }
                } }),
                json!({}),
            );
            assert_eq!(
                diagnostics,
                [(
                    CODE_MULTIPLE_OF.to_owned(),
                    Severity::Error,
                    format!("{EVENTS}/{escaped}/schema/properties/n/multipleOf"),
                    "multipleOf must be a positive number within the binary64 domain".to_owned()
                )],
                "{essence}"
            );
            assert_eq!(
                actual,
                (
                    "multipart".to_owned(),
                    format!("String @{EVENTS}/{escaped}/itemSchema"),
                    true
                ),
                "{essence}"
            );
        }
    }

    #[test]
    fn content_read_as_one_value_is_never_sequential() {
        let jsonl = json!({
            "application/jsonl": {
                "itemSchema": { "type": "string" },
                "schema": { "type": "array", "items": { "type": "string" } }
            }
        });
        let (_temp, ir, sink) = parse_value(&json!({
            "openapi": "3.2.0",
            "paths": { "/events": { "get": {
                "parameters": [
                    { "name": "X-Filter", "in": "header", "content": jsonl.clone() },
                    { "name": "all", "in": "querystring", "content": jsonl.clone() }
                ],
                "responses": { "200": { "description": "ok", "headers": {
                    "X-Tags": { "content": jsonl.clone() }
                } } }
            } } }
        }));
        let message = "'itemSchema' is not supported on 'application/jsonl' and is ignored";
        assert_eq!(
            sites_and_messages(&sink),
            [
                (
                    CODE_ITEM_SCHEMA_IGNORED,
                    Severity::Warning,
                    "/paths/~1events/get/parameters/0/content/application~1jsonl/itemSchema",
                    message
                ),
                (
                    CODE_ITEM_SCHEMA_IGNORED,
                    Severity::Warning,
                    "/paths/~1events/get/parameters/1/content/application~1jsonl/itemSchema",
                    message
                ),
                (
                    CODE_ITEM_SCHEMA_IGNORED,
                    Severity::Warning,
                    "/paths/~1events/get/responses/200/headers/X-Tags/content/application~1jsonl/itemSchema",
                    message
                ),
            ]
        );
        let operation = &ir.operations[0];
        assert_eq!(
            schema_shape(&operation.parameters[0].schema),
            "array @/paths/~1events/get/parameters/0/content/application~1jsonl/schema"
        );
        let querystring = &operation.querystring.as_ref().expect("querystring").media;
        assert_eq!(
            (
                sequence_shape(querystring.sequence.as_ref()),
                schema_shape(&querystring.schema)
            ),
            (
                "none".to_owned(),
                "array @/paths/~1events/get/parameters/1/content/application~1jsonl/schema"
                    .to_owned()
            )
        );
        assert_eq!(
            schema_shape(&operation.responses[0].headers[0].1.schema),
            "array @/paths/~1events/get/responses/200/headers/X-Tags/content/application~1jsonl/schema"
        );
    }

    #[test]
    fn a_sequential_request_body_reads_its_item_schema() {
        let (_temp, ir, sink) = parse_value(&json!({
            "openapi": "3.2.0",
            "paths": { "/events": { "post": {
                "requestBody": { "content": { "application/jsonl": { "itemSchema": { "type": "string" } } } },
                "responses": { "204": { "description": "ok" } }
            } } }
        }));
        assert!(sink.as_slice().is_empty(), "{:#?}", sink.as_slice());
        let media = &ir.operations[0]
            .request_body
            .as_ref()
            .expect("request body")
            .media_types[0];
        assert_eq!(
            (
                sequence_shape(media.sequence.as_ref()),
                schema_shape(&media.schema)
            ),
            (
                "json-lines".to_owned(),
                "String @/paths/~1events/post/requestBody/content/application~1jsonl/itemSchema"
                    .to_owned()
            )
        );
    }

    /// Parses an entry document `openapi.json` together with the other documents it references.
    fn parse_documents(documents: &[(&str, Value)]) -> (TempDir, Ir, DiagnosticSink) {
        let temp = TempDir::new().expect("temp directory");
        std::fs::write(
            temp.path().join("oasts.json"),
            serde_json::to_vec(&json!({
                "schemaVersion": 1,
                "input": { "path": "openapi.json" },
                "output": "generated"
            }))
            .expect("config json"),
        )
        .expect("write config");
        for (name, document) in documents {
            std::fs::write(
                temp.path().join(name),
                serde_json::to_vec(document).expect("document json"),
            )
            .expect("write document");
        }
        let resolved =
            load_single(Some(Path::new("oasts.json")), temp.path()).expect("resolved config");
        let mut sink = DiagnosticSink::new();
        let graph = load_graph(&resolved, &mut InputRecorder::off(), &mut sink).expect("graph");
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        let mut sink = DiagnosticSink::new();
        let ir = parse(&graph, &mut sink).expect("supported OpenAPI version");
        (temp, ir, sink)
    }

    #[test]
    fn an_external_array_component_reports_its_items_once() {
        let narrowed = json!({ "type": "object", "propertyNames": { "pattern": "^a" } });
        let library = json!({
            "openapi": "3.2.0",
            "info": { "title": "lib", "version": "1" },
            "components": { "schemas": { "Arr": { "type": "array", "items": narrowed } } }
        });
        let arr = json!({ "schema": { "$ref": "lib.json#/components/schemas/Arr" } });
        for content in [
            json!({ "application/jsonl": arr.clone() }),
            json!({ "application/jsonl": arr.clone(), "application/json": arr.clone() }),
        ] {
            let (_temp, _ir, sink) = parse_documents(&[
                (
                    "openapi.json",
                    streamed_response_document("3.2.0", content.clone(), json!({})),
                ),
                ("lib.json", library.clone()),
            ]);
            assert_eq!(
                diagnostic_sites(&sink),
                [(
                    CODE_UNAPPLIED_NARROWING,
                    Severity::Warning,
                    "/components/schemas/Arr/items/propertyNames"
                )],
                "{content}"
            );
        }
    }

    #[test]
    fn a_shared_event_content_schema_reports_its_diagnostics_once() {
        let event = json!({ "itemSchema": { "$ref": "#/components/schemas/Event" } });
        let (_temp, ir, sink) = parse_value(&json!({
            "openapi": "3.2.0",
            "paths": { "/events": { "get": { "responses": {
                "200": { "description": "ok", "content": { "text/event-stream": event.clone() } },
                "201": { "description": "ok", "content": { "text/event-stream": event.clone() } }
            } } } },
            "components": { "schemas": { "Event": {
                "type": "object",
                "properties": { "data": {
                    "type": "string",
                    "contentMediaType": "application/json",
                    "contentSchema": { "type": "object", "propertyNames": { "pattern": "^a" } }
                } }
            } } }
        }));
        assert_eq!(
            diagnostic_sites(&sink),
            [(
                CODE_UNAPPLIED_NARROWING,
                Severity::Warning,
                "/components/schemas/Event/properties/data/contentSchema/propertyNames"
            )]
        );
        assert_eq!(
            ir.operations[0].responses[1]
                .media_types
                .iter()
                .map(|media| schema_shape(&media.schema))
                .collect::<Vec<_>>(),
            ["object @/components/schemas/Event/properties/data/contentSchema"]
        );
    }

    #[test]
    fn a_reference_to_a_schema_admitting_everything_is_not_reported() {
        for target in ["Empty", "True"] {
            let (actual, diagnostics) = streamed_response(
                "3.2.0",
                json!({ "application/jsonl": { "schema": { "$ref": format!("#/components/schemas/{target}") } } }),
                json!({ "Empty": {}, "True": true }),
            );
            assert!(diagnostics.is_empty(), "{target}: {diagnostics:#?}");
            assert_eq!(
                actual,
                (
                    "json-lines".to_owned(),
                    format!("any @{EVENTS}/application~1jsonl/schema"),
                    false
                ),
                "{target}"
            );
        }
    }

    #[test]
    fn a_sequential_schema_of_annotations_only_admits_every_value_and_is_not_reported() {
        let annotations = json!({
            "title": "Feed",
            "description": "anything",
            "default": [],
            "deprecated": true,
            "readOnly": true,
            "writeOnly": false,
            "examples": [[1]],
            "example": [1],
            "$comment": "untyped",
            "externalDocs": { "url": "https://example.com" },
            "x-note": 1
        });
        for schema in [
            annotations.clone(),
            json!({ "$ref": "#/components/schemas/Annotated" }),
        ] {
            let (actual, diagnostics) = streamed_response(
                "3.2.0",
                json!({ "application/jsonl": { "schema": schema.clone() } }),
                json!({ "Annotated": annotations.clone() }),
            );
            assert!(diagnostics.is_empty(), "{schema}: {diagnostics:#?}");
            assert_eq!(
                actual,
                (
                    "json-lines".to_owned(),
                    format!("any @{EVENTS}/application~1jsonl/schema"),
                    false
                ),
                "{schema}"
            );
        }
        // One constraint beside the annotations, or beside a reference to a schema admitting everything, is enough to narrow what the schema admits.
        for schema in [
            json!({ "description": "text", "minLength": 1 }),
            json!({ "$ref": "#/components/schemas/Annotated", "minLength": 1 }),
            json!({ "$ref": "#/components/schemas/Empty", "const": 5, "description": "five" }),
        ] {
            let (_, diagnostics) = streamed_response(
                "3.2.0",
                json!({ "application/jsonl": { "schema": schema.clone() } }),
                json!({ "Annotated": annotations.clone(), "Empty": {} }),
            );
            assert_eq!(
                diagnostics
                    .iter()
                    .map(|(code, ..)| code.as_str())
                    .collect::<Vec<_>>(),
                [CODE_SEQUENCE_SCHEMA_NOT_ARRAY],
                "{schema}"
            );
        }
    }

    #[test]
    fn item_schema_identifiers_claim_nothing_before_3_2() {
        let document = |version: &str| {
            streamed_response_document(
                version,
                json!({ "application/jsonl": { "itemSchema": { "$anchor": "Item", "type": "object" } } }),
                json!({ "T": { "$anchor": "Item", "type": "string" } }),
            )
        };
        let (_temp, _ir, sink) = parse_value(&document("3.1.1"));
        assert_eq!(
            diagnostic_sites(&sink),
            [(
                CODE_UNSUPPORTED,
                Severity::Warning,
                "/paths/~1events/get/responses/200/content/application~1jsonl/itemSchema"
            )]
        );
        let (loaded, sink) = load_diagnostics(&document("3.2.0"));
        assert!(!loaded);
        assert_eq!(
            sink.as_slice()
                .iter()
                .map(|diagnostic| (diagnostic.code, diagnostic.severity))
                .collect::<Vec<_>>(),
            [("OASTS2004", Severity::Error)]
        );
    }

    /// A response whose one media type carries every Example Object shape the documentation reader distinguishes.
    fn examples_document(version: &str) -> Value {
        json!({
            "openapi": version,
            "paths": { "/r": { "get": { "responses": { "200": {
                "description": "ok",
                "content": { "application/json": {
                    "example": { "short": true },
                    "examples": {
                        "data": { "dataValue": { "id": 1 } },
                        "serialized": { "serializedValue": "id=1" },
                        "both": { "dataValue": { "id": 2 }, "serializedValue": "id=2" },
                        "legacy": { "value": { "id": 3 } },
                        "referenced": { "$ref": "#/components/examples/Shared" },
                        "referencedLegacy": { "$ref": "#/components/examples/Old" },
                        "dataAndValue": { "dataValue": { "id": 4 }, "value": { "id": 40 } },
                        "serializedAndValue": { "serializedValue": "id=5", "value": { "id": 50 } },
                        "serializedAndExternal": {
                            "serializedValue": "id=6",
                            "externalValue": "https://example.com/6"
                        },
                        "notString": { "serializedValue": 7, "value": { "id": 7 } },
                        "allButValue": {
                            "dataValue": { "id": 12 },
                            "serializedValue": "id=12",
                            "externalValue": "https://example.com/12"
                        },
                        "notStringExternal": {
                            "serializedValue": 13,
                            "externalValue": "https://example.com/13"
                        },
                        "external": { "externalValue": "https://example.com/8" },
                        "scalar": 9
                    }
                } }
            } } } } },
            "components": { "examples": {
                "Shared": { "dataValue": { "id": 10 } },
                "Old": { "value": { "id": 11 } }
            } }
        })
    }

    fn media_examples(ir: &Ir) -> Vec<(&str, &ExampleValue)> {
        ir.operations[0].responses[0].media_types[0]
            .examples
            .iter()
            .map(|(name, value)| (name.as_str(), value))
            .collect()
    }

    fn sorted_sites(sink: &DiagnosticSink) -> Vec<(&str, Severity, &str)> {
        let mut sites = diagnostic_sites(sink);
        sites.sort_unstable();
        sites
    }

    const EXAMPLES_AT: &str = "/paths/~1r/get/responses/200/content/application~1json/examples";

    #[test]
    fn example_objects_show_data_value_then_serialized_value_then_value_from_3_2() {
        let (_temp, ir, sink) = parse_value(&examples_document("3.2.0"));
        let data = |value: Value| ExampleValue::Data(value);
        let serialized = |text: &str| ExampleValue::Serialized(text.to_owned());
        assert_eq!(
            media_examples(&ir),
            [
                ("example", &data(json!({ "short": true }))),
                ("data", &data(json!({ "id": 1 }))),
                ("serialized", &serialized("id=1")),
                ("both", &data(json!({ "id": 2 }))),
                ("legacy", &data(json!({ "id": 3 }))),
                ("referenced", &data(json!({ "id": 10 }))),
                ("referencedLegacy", &data(json!({ "id": 11 }))),
                ("dataAndValue", &data(json!({ "id": 4 }))),
                ("serializedAndValue", &serialized("id=5")),
                ("serializedAndExternal", &serialized("id=6")),
                ("notString", &data(json!({ "id": 7 }))),
                ("allButValue", &data(json!({ "id": 12 }))),
            ]
        );
        let at = |path: &str| format!("{EXAMPLES_AT}/{path}");
        let mut expected = [
            (
                at("allButValue/externalValue"),
                "an Example Object may not carry both 'serializedValue' and 'externalValue'; 'dataValue' is shown and both are ignored",
            ),
            (
                at("dataAndValue/value"),
                "an Example Object may not carry both 'dataValue' and 'value'; 'dataValue' is shown and 'value' is ignored",
            ),
            // A `serializedValue` that is not a string is passed over, so the `value` beside it is what the documentation shows.
            (
                at("notString/serializedValue"),
                "Example Object 'serializedValue' must be a string and is ignored",
            ),
            (
                at("notString/value"),
                "an Example Object may not carry both 'serializedValue' and 'value'; 'value' is shown and 'serializedValue' is ignored",
            ),
            (
                at("notStringExternal/externalValue"),
                "an Example Object may not carry both 'serializedValue' and 'externalValue'; neither is shown",
            ),
            (
                at("notStringExternal/serializedValue"),
                "Example Object 'serializedValue' must be a string and is ignored",
            ),
            (
                at("serializedAndExternal/externalValue"),
                "an Example Object may not carry both 'serializedValue' and 'externalValue'; 'serializedValue' is shown and 'externalValue' is ignored",
            ),
            (
                at("serializedAndValue/value"),
                "an Example Object may not carry both 'serializedValue' and 'value'; 'serializedValue' is shown and 'value' is ignored",
            ),
        ];
        expected.sort_unstable();
        let mut reported = sink
            .as_slice()
            .iter()
            .map(|diagnostic| {
                assert_eq!(
                    (diagnostic.code, diagnostic.severity),
                    (CODE_EXAMPLE_FIELDS, Severity::Warning)
                );
                (
                    diagnostic
                        .json_pointer
                        .as_deref()
                        .unwrap_or_default()
                        .to_owned(),
                    diagnostic.message.as_str(),
                )
            })
            .collect::<Vec<_>>();
        reported.sort_unstable();
        assert_eq!(
            reported,
            expected
                .iter()
                .map(|(pointer, message)| (pointer.clone(), *message))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn example_objects_before_3_2_show_value_and_report_the_newer_fields() {
        for version in ["3.0.4", "3.1.2"] {
            let (_temp, ir, sink) = parse_value(&examples_document(version));
            let data = |value: Value| ExampleValue::Data(value);
            assert_eq!(
                media_examples(&ir),
                [
                    ("example", &data(json!({ "short": true }))),
                    ("legacy", &data(json!({ "id": 3 }))),
                    ("referencedLegacy", &data(json!({ "id": 11 }))),
                    ("dataAndValue", &data(json!({ "id": 40 }))),
                    ("serializedAndValue", &data(json!({ "id": 50 }))),
                    ("notString", &data(json!({ "id": 7 }))),
                ],
                "{version}"
            );
            let at = |path: &str| format!("{EXAMPLES_AT}/{path}");
            let mut expected = vec![
                "/components/examples/Shared/dataValue".to_owned(),
                at("allButValue/dataValue"),
                at("allButValue/serializedValue"),
                at("notStringExternal/serializedValue"),
                at("both/dataValue"),
                at("both/serializedValue"),
                at("data/dataValue"),
                at("dataAndValue/dataValue"),
                at("notString/serializedValue"),
                at("serialized/serializedValue"),
                at("serializedAndExternal/serializedValue"),
                at("serializedAndValue/serializedValue"),
            ];
            expected.sort_unstable();
            assert_eq!(
                sorted_sites(&sink),
                expected
                    .iter()
                    .map(|pointer| (CODE_UNSUPPORTED, Severity::Warning, pointer.as_str()))
                    .collect::<Vec<_>>(),
                "{version}"
            );
        }
    }

    fn dialect_document(version: &str, root_dialect: &str, schemas: Value) -> Value {
        json!({
            "openapi": version,
            "jsonSchemaDialect": root_dialect,
            "paths": {},
            "components": { "schemas": schemas }
        })
    }

    #[test]
    fn openapi_and_json_schema_2020_12_dialects_are_recognised() {
        let (_temp, _ir, sink) = parse_value(&dialect_document(
            "3.1.0",
            "https://spec.openapis.org/oas/3.1/dialect/base",
            json!({
                "Plain": { "$schema": "https://json-schema.org/draft/2020-12/schema" },
                "Fragment": { "$schema": "https://json-schema.org/draft/2020-12/schema#" },
                "Dated": { "$schema": "https://spec.openapis.org/oas/3.1/dialect/2024-11-10" },
                "Next": { "$schema": "https://spec.openapis.org/oas/3.2/dialect/2025-09-17" }
            }),
        ));
        assert_eq!(diagnostic_sites(&sink), []);
    }

    /// Each unrecognized dialect is reported once, at its first appearance, however many schemas declare it — on the sequential path and on the forked one alike.
    #[test]
    fn each_unrecognized_dialect_is_reported_once() {
        let mut schemas = Map::new();
        for (name, dialect) in [
            ("Draft7", json!("http://json-schema.org/draft-07/schema#")),
            (
                "Draft7Again",
                json!("http://json-schema.org/draft-07/schema#"),
            ),
            ("SameAsRoot", json!("https://example.com/dialect")),
            ("NotAString", json!(7)),
            (
                "NoName",
                json!("https://spec.openapis.org/oas/3.1/dialect/"),
            ),
            (
                "Nested",
                json!("https://spec.openapis.org/oas/3.2/dialect/base/extra"),
            ),
            (
                "Draft2019",
                json!("https://json-schema.org/draft/2019-09/schema"),
            ),
        ] {
            schemas.insert(name.to_owned(), json!({ "$schema": dialect }));
        }
        let expected = [
            "/jsonSchemaDialect",
            "/components/schemas/Draft7/$schema",
            "/components/schemas/NotAString/$schema",
            "/components/schemas/NoName/$schema",
            "/components/schemas/Nested/$schema",
            "/components/schemas/Draft2019/$schema",
        ]
        .map(|pointer| (CODE_UNRECOGNIZED_DIALECT, Severity::Warning, pointer));
        for padding in [0, PARALLEL_PARSE_MIN_ITEMS] {
            let mut schemas = schemas.clone();
            for index in 0..padding {
                schemas.insert(
                    format!("Padding{index}"),
                    json!({ "$schema": "http://json-schema.org/draft-07/schema#" }),
                );
            }
            let (_temp, _ir, sink) = parse_value(&dialect_document(
                "3.2.0",
                "https://example.com/dialect",
                Value::Object(schemas),
            ));
            assert_eq!(diagnostic_sites(&sink), expected, "{padding}");
        }
    }

    #[test]
    fn json_schema_dialect_is_reported_and_ignored_in_3_0() {
        let (_temp, _ir, sink) = parse_value(&dialect_document(
            "3.0.4",
            "https://example.com/dialect",
            json!({ "Draft7": { "$schema": "http://json-schema.org/draft-07/schema#" } }),
        ));
        assert_eq!(
            diagnostic_sites(&sink),
            [(CODE_UNSUPPORTED, Severity::Warning, "/jsonSchemaDialect")]
        );
    }

    /// An example named like a data keyword is still an Example Object, so the loader reads the document its `$ref` names.
    #[test]
    fn an_example_named_example_or_value_is_shown() {
        let temp = TempDir::new().expect("temp directory");
        std::fs::write(
            temp.path().join("oasts.json"),
            r#"{"schemaVersion":1,"input":{"path":"openapi.json"},"output":"generated"}"#,
        )
        .expect("write config");
        std::fs::write(
            temp.path().join("examples.json"),
            r#"{"Ex":{"value":{"external":true}}}"#,
        )
        .expect("write examples");
        let document = json!({
            "openapi": "3.2.0",
            "paths": { "/r": { "get": { "responses": { "200": {
                "description": "ok",
                "content": { "application/json": { "examples": {
                    "example": { "$ref": "./examples.json#/Ex" },
                    "value": { "$ref": "#/components/examples/Local" }
                } } }
            } } } } },
            "components": { "examples": {
                "Local": { "dataValue": { "local": true } }
            } }
        });
        std::fs::write(
            temp.path().join("openapi.json"),
            serde_json::to_vec(&document).expect("document json"),
        )
        .expect("write document");
        let config =
            load_single(Some(Path::new("oasts.json")), temp.path()).expect("resolved config");
        let mut sink = DiagnosticSink::new();
        let graph = load_graph(&config, &mut InputRecorder::off(), &mut sink).expect("graph");
        assert_eq!(graph.documents().len(), 2);

        let ir = parse(&graph, &mut sink).expect("supported version");

        assert_eq!(diagnostic_sites(&sink), []);
        assert_eq!(
            media_examples(&ir),
            [
                ("example", &ExampleValue::Data(json!({ "external": true }))),
                ("value", &ExampleValue::Data(json!({ "local": true }))),
            ]
        );
    }

    #[test]
    fn a_media_type_component_named_examples_keeps_an_example_named_data_value() {
        let named = |component: &str| {
            json!({
                "openapi": "3.2.0",
                "info": { "title": "t", "version": "1" },
                "paths": { "/r": { "get": { "responses": { "200": {
                    "description": "ok",
                    "content": { "application/json": {
                        "$ref": format!("#/components/mediaTypes/{component}")
                    } }
                } } } } },
                "components": { "mediaTypes": { component: {
                    "schema": { "type": "string" },
                    "examples": {
                        "dataValue": { "$ref": "examples.json#/components/examples/Named" },
                        "other": { "dataValue": "o" }
                    }
                } } }
            })
        };
        let shared = json!({ "components": { "examples": { "Named": { "dataValue": "n" } } } });
        for component in ["examples", "plain"] {
            let (_temp, ir, sink) = parse_documents(&[
                ("openapi.json", named(component)),
                ("examples.json", shared.clone()),
            ]);
            assert!(sink.as_slice().is_empty(), "{:?}", sink.as_slice());
            assert_eq!(
                media_examples(&ir),
                [
                    ("dataValue", &ExampleValue::Data(json!("n"))),
                    ("other", &ExampleValue::Data(json!("o"))),
                ],
                "{component}"
            );
        }
    }

    #[test]
    fn an_encoding_named_examples_follows_a_header_named_data_value() {
        for version in ["3.1.0", "3.2.0"] {
            let entry = json!({
                "openapi": version,
                "info": { "title": "t", "version": "1" },
                "paths": { "/r": { "post": {
                    "requestBody": { "content": { "multipart/form-data": {
                        "schema": { "type": "object" },
                        "encoding": { "examples": { "headers": {
                            "dataValue": { "$ref": "headers.json#/H" }
                        } } }
                    } } },
                    "responses": { "204": { "description": "ok" } }
                } } }
            });
            let headers = json!({ "H": { "required": true, "schema": { "type": "string" } } });
            let (_temp, ir, sink) =
                parse_documents(&[("openapi.json", entry), ("headers.json", headers)]);
            assert!(
                sink.as_slice().is_empty(),
                "{version}: {:?}",
                sink.as_slice()
            );
            let body = ir.operations[0]
                .request_body
                .as_ref()
                .expect("request body");
            let encodings = &body.media_types[0].encodings;
            assert_eq!(encodings.len(), 1, "{version}");
            assert_eq!(encodings[0].0, "examples", "{version}");
            let headers = &encodings[0].1.headers;
            assert_eq!(headers.len(), 1, "{version}");
            assert_eq!(headers[0].0, "dataValue", "{version}");
            assert!(headers[0].1.required, "{version}");
            assert_eq!(
                (
                    headers[0].1.source.source_id.rsplit('/').next(),
                    headers[0].1.source.json_pointer.as_str()
                ),
                (Some("headers.json"), "/H"),
                "{version}"
            );
        }
    }

    #[test]
    fn a_webhook_named_example_or_value_loads_its_referenced_schema() {
        let operation = |operation_id: &str| {
            json!({ "post": {
                "operationId": operation_id,
                "requestBody": { "content": { "application/json": {
                    "schema": { "$ref": "schemas.json#/S" }
                } } },
                "responses": { "204": { "description": "ok" } }
            } })
        };
        for version in ["3.1.0", "3.2.0"] {
            let entry = json!({
                "openapi": version,
                "info": { "title": "t", "version": "1" },
                "webhooks": { "example": operation("onExample"), "value": operation("onValue") }
            });
            let schemas = json!({ "S": { "type": "string" } });
            let (_temp, ir, sink) =
                parse_documents(&[("openapi.json", entry), ("schemas.json", schemas)]);
            assert!(
                sink.as_slice().is_empty(),
                "{version}: {:?}",
                sink.as_slice()
            );
            assert_eq!(
                ir.webhooks
                    .iter()
                    .map(|webhook| (
                        webhook.name.as_str(),
                        webhook.operations[0].operation_id.as_deref()
                    ))
                    .collect::<Vec<_>>(),
                [("example", Some("onExample")), ("value", Some("onValue"))],
                "{version}"
            );
        }
    }

    #[test]
    fn a_response_header_named_schema_loads_its_referenced_schema() {
        for version in ["3.0.3", "3.1.0"] {
            let entry = json!({
                "openapi": version,
                "info": { "title": "t", "version": "1" },
                "paths": { "/r": { "get": { "responses": { "200": {
                    "description": "ok",
                    "headers": { "schema": { "schema": { "$ref": "schemas.json#/S" } } }
                } } } } }
            });
            let schemas = json!({ "S": { "type": "string" } });
            let (_temp, ir, sink) =
                parse_documents(&[("openapi.json", entry), ("schemas.json", schemas)]);
            assert!(
                sink.as_slice().is_empty(),
                "{version}: {:?}",
                sink.as_slice()
            );
            assert_eq!(
                ir.operations[0].responses[0]
                    .headers
                    .iter()
                    .map(|(name, _)| name.as_str())
                    .collect::<Vec<_>>(),
                ["schema"],
                "{version}"
            );
        }
    }

    #[test]
    fn a_link_reads_its_parameters_and_request_body_as_data() {
        for version in ["3.0.3", "3.1.0", "3.2.0"] {
            let entry = json!({
                "openapi": version,
                "info": { "title": "t", "version": "1" },
                "paths": { "/a": { "get": {
                    "operationId": "getA",
                    "parameters": [
                        { "name": "example", "in": "query", "schema": { "type": "string" } },
                        { "name": "value", "in": "query", "schema": { "type": "string" } },
                        { "name": "other", "in": "query", "schema": { "type": "string" } }
                    ],
                    "responses": { "200": {
                        "description": "ok",
                        "links": { "L": {
                            "operationId": "getA",
                            "parameters": {
                                "example": { "$ref": "./missing.json" },
                                "value": { "$ref": "#/paths/~1a" },
                                "other": { "schema": { "$anchor": "not valid!" } }
                            },
                            "requestBody": { "$ref": "./missing.json" }
                        } }
                    } }
                } } }
            });
            let (_temp, ir, sink) = parse_documents(&[("openapi.json", entry)]);
            assert!(
                sink.as_slice().is_empty(),
                "{version}: {:?}",
                sink.as_slice()
            );
            let links = &ir.operations[0].responses[0].links;
            assert_eq!(links.len(), 1, "{version}");
            assert_eq!(
                links[0]
                    .parameters
                    .iter()
                    .map(|(name, _)| name.as_str())
                    .collect::<Vec<_>>(),
                ["example", "value", "other"],
                "{version}"
            );
        }
    }

    #[test]
    fn an_extension_value_is_data_while_a_map_member_named_like_one_is_walked() {
        for version in ["3.0.3", "3.1.0", "3.2.0"] {
            let entry = json!({
                "openapi": version,
                "info": { "title": "t", "version": "1" },
                "servers": [{
                    "url": "https://{value}.example.test",
                    "variables": { "value": { "default": "api", "x-r": { "$ref": "./missing.json" } } }
                }],
                "x-cycle": { "content": { "schema": { "$ref": "#/x-cycle" } } },
                "x-named": { "headers": { "example": { "schema": { "$ref": "./missing.json" } } } },
                "x-plain": { "bar": { "$ref": "#/x-plain" } },
                "paths": { "/r": { "get": {
                    "x-operation": { "$ref": "./missing.json" },
                    "responses": { "200": {
                        "description": "ok",
                        "headers": { "x-next": { "schema": { "$ref": "schemas.json#/S" } } }
                    } }
                } } }
            });
            let schemas = json!({ "S": { "type": "string" } });
            let (_temp, ir, sink) =
                parse_documents(&[("openapi.json", entry), ("schemas.json", schemas)]);
            assert!(
                sink.as_slice().is_empty(),
                "{version}: {:?}",
                sink.as_slice()
            );
            assert_eq!(
                ir.operations[0].responses[0]
                    .headers
                    .iter()
                    .map(|(name, _)| name.as_str())
                    .collect::<Vec<_>>(),
                ["x-next"],
                "{version}"
            );
        }
    }

    const UP_REQUEST: &str = "/paths/~1up/post/requestBody/content";
    const UP_RESPONSE: &str = "/paths/~1up/post/responses/200/content";

    /// A document whose one operation, `POST /up`, takes `request` as its request-body content and answers 200 with `response`.
    fn encoding_document(version: &str, request: Value, response: Value) -> Value {
        json!({
            "openapi": version,
            "paths": { "/up": { "post": {
                "requestBody": { "content": request },
                "responses": { "200": { "description": "ok", "content": response } }
            } } }
        })
    }

    /// Every diagnostic as `(code, severity, pointer, message)`, sorted so that a test does not depend on the order parsing visits the document in.
    fn sorted_diagnostics(sink: &DiagnosticSink) -> Vec<Owned> {
        sorted(
            sites_and_messages(sink)
                .into_iter()
                .map(|(code, severity, pointer, message)| {
                    (
                        code.to_owned(),
                        severity,
                        pointer.to_owned(),
                        message.to_owned(),
                    )
                })
                .collect(),
        )
    }

    fn sorted(mut diagnostics: Vec<Owned>) -> Vec<Owned> {
        diagnostics.sort();
        diagnostics
    }

    fn diagnostic(code: &str, severity: Severity, pointer: &str, message: &str) -> Owned {
        (
            code.to_owned(),
            severity,
            pointer.to_owned(),
            message.to_owned(),
        )
    }

    /// Every Encoding Object of a media type, depth first, as its pointer below the media type and its `contentType` list (`-` when absent).
    fn encoding_tree(media: &MediaType) -> Vec<String> {
        let base = &media.source.json_pointer;
        media
            .encoding_objects()
            .map(|encoding| {
                format!(
                    "{} {}",
                    encoding
                        .source
                        .json_pointer
                        .strip_prefix(base.as_str())
                        .unwrap_or(&encoding.source.json_pointer),
                    encoding
                        .content_type
                        .as_ref()
                        .map_or_else(|| "-".to_owned(), |values| values.join(", "))
                )
            })
            .collect()
    }

    fn request_media<'ir>(ir: &'ir Ir, essence: &str) -> &'ir MediaType {
        ir.operations[0]
            .request_body
            .as_ref()
            .expect("request body")
            .media_types
            .iter()
            .find(|media| media.essence == essence)
            .expect("request media type")
    }

    fn response_media<'ir>(ir: &'ir Ir, essence: &str) -> &'ir MediaType {
        ir.operations[0].responses[0]
            .media_types
            .iter()
            .find(|media| media.essence == essence)
            .expect("response media type")
    }

    #[test]
    fn positional_and_nested_encodings_parse_in_3_2() {
        let mixed = json!({
            "schema": { "type": "array" },
            "prefixEncoding": [
                {
                    "contentType": "multipart/mixed",
                    "prefixEncoding": [{ "contentType": "text/plain" }],
                    "itemEncoding": { "contentType": "image/png" }
                },
                {
                    "contentType": "application/json",
                    "headers": { "X-Id": { "schema": { "type": "string" } } }
                }
            ],
            "itemEncoding": {
                "contentType": "multipart/form-data",
                "encoding": { "note": { "contentType": "text/csv" } }
            }
        });
        let form = json!({
            "encoding": { "file": {
                "contentType": "multipart/mixed",
                "prefixEncoding": [{ "contentType": "image/png" }]
            } }
        });
        let (_temp, ir, sink) = parse_value(&encoding_document(
            "3.2.0",
            json!({ "multipart/mixed": mixed.clone(), "multipart/form-data": form.clone() }),
            json!({ "multipart/mixed": mixed, "multipart/form-data": form }),
        ));
        assert_eq!(sorted_diagnostics(&sink), []);
        for media in [
            request_media(&ir, "multipart/mixed"),
            response_media(&ir, "multipart/mixed"),
        ] {
            assert_eq!(
                encoding_tree(media),
                [
                    "/prefixEncoding/0 multipart/mixed",
                    "/prefixEncoding/0/prefixEncoding/0 text/plain",
                    "/prefixEncoding/0/itemEncoding image/png",
                    "/prefixEncoding/1 application/json",
                    "/itemEncoding multipart/form-data",
                    "/itemEncoding/encoding/note text/csv",
                ]
            );
            assert!(media.encodings.is_empty());
            assert_eq!(media.prefix_encodings[1].headers[0].0, "X-Id");
            assert_eq!(media.sequence, None);
        }
        for media in [
            request_media(&ir, "multipart/form-data"),
            response_media(&ir, "multipart/form-data"),
        ] {
            assert_eq!(
                encoding_tree(media),
                [
                    "/encoding/file multipart/mixed",
                    "/encoding/file/prefixEncoding/0 image/png",
                ]
            );
        }
    }

    #[test]
    fn positional_and_nested_encodings_require_3_2() {
        for version in ["3.0.3", "3.1.1"] {
            let mut document = encoding_document(
                version,
                json!({
                    "multipart/mixed": { "prefixEncoding": [{}], "itemEncoding": {} },
                    "multipart/form-data": { "encoding": { "file": {
                        "contentType": "multipart/mixed",
                        "encoding": {},
                        "prefixEncoding": [],
                        "itemEncoding": {}
                    } } }
                }),
                json!({
                    "multipart/mixed": { "itemEncoding": {} },
                    "multipart/form-data": { "encoding": { "file": {
                        "contentType": "multipart/mixed",
                        "prefixEncoding": []
                    } } }
                }),
            );
            document["paths"]["/up"]["post"]["parameters"] = json!([{
                "name": "X-Filter",
                "in": "header",
                "content": { "application/json": { "prefixEncoding": [] } }
            }]);
            let (_temp, ir, sink) = parse_value(&document);
            let media =
                |field: &str| format!("media type '{field}' requires OpenAPI 3.2 and is ignored");
            let nested = |field: &str| {
                format!("Encoding Object '{field}' requires OpenAPI 3.2 and is ignored")
            };
            let file = format!("{UP_REQUEST}/multipart~1form-data/encoding/file");
            assert_eq!(
                sorted_diagnostics(&sink),
                sorted(vec![
                    diagnostic(
                        CODE_UNSUPPORTED,
                        Severity::Warning,
                        "/paths/~1up/post/parameters/0/content/application~1json/prefixEncoding",
                        &media("prefixEncoding")
                    ),
                    diagnostic(
                        CODE_UNSUPPORTED,
                        Severity::Warning,
                        &format!("{UP_REQUEST}/multipart~1mixed/prefixEncoding"),
                        &media("prefixEncoding")
                    ),
                    diagnostic(
                        CODE_UNSUPPORTED,
                        Severity::Warning,
                        &format!("{UP_REQUEST}/multipart~1mixed/itemEncoding"),
                        &media("itemEncoding")
                    ),
                    diagnostic(
                        CODE_UNSUPPORTED,
                        Severity::Warning,
                        &format!("{file}/encoding"),
                        &nested("encoding")
                    ),
                    diagnostic(
                        CODE_UNSUPPORTED,
                        Severity::Warning,
                        &format!("{file}/prefixEncoding"),
                        &nested("prefixEncoding")
                    ),
                    diagnostic(
                        CODE_UNSUPPORTED,
                        Severity::Warning,
                        &format!("{file}/itemEncoding"),
                        &nested("itemEncoding")
                    ),
                    diagnostic(
                        CODE_UNSUPPORTED,
                        Severity::Warning,
                        &format!("{UP_RESPONSE}/multipart~1mixed/itemEncoding"),
                        &media("itemEncoding")
                    ),
                    diagnostic(
                        CODE_UNSUPPORTED,
                        Severity::Warning,
                        &format!("{UP_RESPONSE}/multipart~1form-data/encoding"),
                        "response media type 'encoding' applies only from OpenAPI 3.2 and is ignored"
                    ),
                ]),
                "{version}"
            );
            assert_eq!(
                encoding_tree(request_media(&ir, "multipart/form-data")),
                ["/encoding/file multipart/mixed"],
                "{version}"
            );
            assert_eq!(
                encoding_tree(request_media(&ir, "multipart/mixed")),
                Vec::<String>::new(),
                "{version}"
            );
            assert_eq!(
                encoding_tree(response_media(&ir, "multipart/mixed")),
                Vec::<String>::new(),
                "{version}"
            );
        }
    }

    #[test]
    fn response_encoding_is_reported_before_3_2_on_form_content_only() {
        const MESSAGE: &str =
            "response media type 'encoding' applies only from OpenAPI 3.2 and is ignored";
        for version in ["3.0.3", "3.1.1"] {
            let (_temp, ir, sink) = parse_value(&encoding_document(
                version,
                json!({
                    "application/x-www-form-urlencoded": { "encoding": { "a": { "style": "form" } } }
                }),
                json!({
                    "application/x-www-form-urlencoded": { "encoding": { "a": { "style": "form" } } },
                    "multipart/form-data": { "encoding": { "b": { "contentType": "text/plain" } } },
                    "application/json": { "encoding": { "c": { "contentType": "text/plain" } } },
                    "text/plain": {}
                }),
            ));
            assert_eq!(
                sorted_diagnostics(&sink),
                sorted(vec![
                    diagnostic(
                        CODE_UNSUPPORTED,
                        Severity::Warning,
                        &format!("{UP_RESPONSE}/application~1x-www-form-urlencoded/encoding"),
                        MESSAGE
                    ),
                    diagnostic(
                        CODE_UNSUPPORTED,
                        Severity::Warning,
                        &format!("{UP_RESPONSE}/multipart~1form-data/encoding"),
                        MESSAGE
                    ),
                ]),
                "{version}"
            );
            assert_eq!(
                encoding_tree(request_media(&ir, "application/x-www-form-urlencoded")),
                ["/encoding/a -"],
                "{version}"
            );
            for essence in ["application/x-www-form-urlencoded", "multipart/form-data"] {
                assert_eq!(
                    encoding_tree(response_media(&ir, essence)),
                    Vec::<String>::new(),
                    "{version} {essence}"
                );
            }
        }
        let (_temp, ir, sink) = parse_value(&encoding_document(
            "3.2.0",
            json!({}),
            json!({
                "application/x-www-form-urlencoded": { "encoding": { "a": { "style": "form" } } },
                "multipart/form-data": { "encoding": { "b": { "contentType": "text/plain" } } },
                "application/json": { "encoding": { "c": { "contentType": "text/plain" } } }
            }),
        ));
        assert_eq!(sorted_diagnostics(&sink), Vec::<Owned>::new());
        assert_eq!(
            encoding_tree(response_media(&ir, "multipart/form-data")),
            ["/encoding/b text/plain"]
        );
    }

    #[test]
    fn tag_summary_parent_and_kind_require_3_2() {
        let tags = json!([
            { "name": "pets", "summary": "Pets", "parent": "animals", "kind": "nav" },
            { "name": "animals", "description": "Animals", "externalDocs": { "url": "https://example.test" } },
            "not-an-object",
            { "name": "rest", "kind": "audience" }
        ]);
        for version in ["3.0.3", "3.1.1"] {
            let message =
                |field: &str| format!("tag '{field}' requires OpenAPI 3.2 and is ignored");
            let (_temp, _ir, sink) = parse_value(&json!({
                "openapi": version,
                "tags": tags,
                "paths": {}
            }));
            assert_eq!(
                sorted_diagnostics(&sink),
                sorted(vec![
                    diagnostic(
                        CODE_UNSUPPORTED,
                        Severity::Warning,
                        "/tags/0/summary",
                        &message("summary")
                    ),
                    diagnostic(
                        CODE_UNSUPPORTED,
                        Severity::Warning,
                        "/tags/0/parent",
                        &message("parent")
                    ),
                    diagnostic(
                        CODE_UNSUPPORTED,
                        Severity::Warning,
                        "/tags/0/kind",
                        &message("kind")
                    ),
                    diagnostic(
                        CODE_UNSUPPORTED,
                        Severity::Warning,
                        "/tags/3/kind",
                        &message("kind")
                    ),
                ]),
                "{version}"
            );
        }
        let (_temp, _ir, sink) = parse_value(&json!({
            "openapi": "3.2.0",
            "tags": tags,
            "paths": {}
        }));
        assert_eq!(sorted_diagnostics(&sink), Vec::<Owned>::new());
    }

    #[test]
    fn server_name_requires_3_2() {
        let document = |version: &str| {
            json!({
                "openapi": version,
                "servers": [{ "url": "https://api.example.test", "name": "production" }, { "url": "/v2" }],
                "paths": { "/pets": {
                    "servers": [{ "url": "https://pets.example.test", "name": "pets" }],
                    "get": {
                        "servers": [{ "url": "https://ops.example.test", "name": "operation" }],
                        "responses": { "200": { "description": "ok", "links": {
                            "next": {
                                "operationId": "listPets",
                                "server": { "url": "https://link.example.test", "name": "linked" }
                            },
                            "plain": {
                                "operationId": "listPets",
                                "server": { "url": "https://plain.example.test" }
                            }
                        } } }
                    }
                } }
            })
        };
        for version in ["3.0.3", "3.1.1"] {
            let (_temp, _ir, sink) = parse_value(&document(version));
            assert_eq!(
                sorted_diagnostics(&sink),
                sorted(
                    [
                        "/servers/0/name",
                        "/paths/~1pets/servers/0/name",
                        "/paths/~1pets/get/servers/0/name",
                        "/paths/~1pets/get/responses/200/links/next/server/name",
                    ]
                    .map(|pointer| diagnostic(
                        CODE_UNSUPPORTED,
                        Severity::Warning,
                        pointer,
                        "server 'name' requires OpenAPI 3.2 and is ignored"
                    ))
                    .to_vec()
                ),
                "{version}"
            );
        }
        let (_temp, _ir, sink) = parse_value(&document("3.2.0"));
        assert_eq!(sorted_diagnostics(&sink), Vec::<Owned>::new());
    }

    #[test]
    fn xml_node_type_requires_3_2() {
        let document = |version: &str| {
            json!({
                "openapi": version,
                "paths": {},
                "components": { "schemas": {
                    "Pet": {
                        "type": "object",
                        "xml": { "name": "pet", "nodeType": "element" },
                        "properties": {
                            "id": { "type": "string", "xml": { "nodeType": "attribute" } },
                            "tag": { "type": "string", "xml": { "name": "tag", "wrapped": true } }
                        }
                    }
                } }
            })
        };
        for version in ["3.0.3", "3.1.1"] {
            let (_temp, _ir, sink) = parse_value(&document(version));
            assert_eq!(
                sorted_diagnostics(&sink),
                sorted(
                    [
                        "/components/schemas/Pet/xml/nodeType",
                        "/components/schemas/Pet/properties/id/xml/nodeType",
                    ]
                    .map(|pointer| diagnostic(
                        CODE_UNSUPPORTED,
                        Severity::Warning,
                        pointer,
                        "XML Object 'nodeType' requires OpenAPI 3.2 and is ignored"
                    ))
                    .to_vec()
                ),
                "{version}"
            );
        }
        let (_temp, _ir, sink) = parse_value(&document("3.2.0"));
        assert_eq!(sorted_diagnostics(&sink), Vec::<Owned>::new());
    }

    #[test]
    fn positional_and_nested_encodings_do_not_apply_to_content_read_as_one_value() {
        let (_temp, ir, sink) = parse_value(&json!({
            "openapi": "3.2.0",
            "paths": { "/up": { "get": {
                "parameters": [
                    {
                        "name": "X-Filter",
                        "in": "header",
                        "content": { "application/json": { "prefixEncoding": [] } }
                    },
                    {
                        "name": "all",
                        "in": "querystring",
                        "content": { "application/x-www-form-urlencoded": {
                            "itemEncoding": {},
                            "encoding": { "a": {
                                "contentType": "multipart/mixed",
                                "prefixEncoding": []
                            } }
                        } }
                    }
                ],
                "responses": { "200": { "description": "ok", "headers": {
                    "X-Tags": { "content": { "multipart/mixed": { "itemEncoding": {} } } }
                } } }
            } } }
        }));
        let media = |field: &str| {
            format!(
                "'{field}' does not apply to parameter, header or querystring content and is ignored"
            )
        };
        let querystring = "/paths/~1up/get/parameters/1/content/application~1x-www-form-urlencoded";
        assert_eq!(
            sorted_diagnostics(&sink),
            sorted(vec![
                diagnostic(
                    CODE_ENCODING_IGNORED,
                    Severity::Warning,
                    "/paths/~1up/get/parameters/0/content/application~1json/prefixEncoding",
                    &media("prefixEncoding")
                ),
                diagnostic(
                    CODE_ENCODING_IGNORED,
                    Severity::Warning,
                    &format!("{querystring}/itemEncoding"),
                    &media("itemEncoding")
                ),
                diagnostic(
                    CODE_ENCODING_IGNORED,
                    Severity::Warning,
                    &format!("{querystring}/encoding/a/prefixEncoding"),
                    "nested 'prefixEncoding' does not apply to parameter, header or querystring content and is ignored"
                ),
                diagnostic(
                    CODE_ENCODING_IGNORED,
                    Severity::Warning,
                    "/paths/~1up/get/responses/200/headers/X-Tags/content/multipart~1mixed/itemEncoding",
                    &media("itemEncoding")
                ),
            ])
        );
        assert_eq!(
            encoding_tree(
                &ir.operations[0]
                    .querystring
                    .as_ref()
                    .expect("querystring")
                    .media
            ),
            ["/encoding/a multipart/mixed"]
        );
    }

    #[test]
    fn positional_encodings_apply_only_to_multipart_media() {
        let (_temp, ir, sink) = parse_value(&encoding_document(
            "3.2.0",
            json!({
                "application/json": { "prefixEncoding": [], "itemEncoding": {} },
                "application/x-www-form-urlencoded": {
                    "encoding": { "a": { "contentType": "text/plain" } },
                    "itemEncoding": {}
                }
            }),
            json!({ "text/plain": { "prefixEncoding": [{}] } }),
        ));
        let ignored = |field: &str, essence: &str| {
            format!("'{field}' applies only to multipart media types and is ignored on '{essence}'")
        };
        assert_eq!(
            sorted_diagnostics(&sink),
            sorted(vec![
                diagnostic(
                    CODE_ENCODING_IGNORED,
                    Severity::Warning,
                    &format!("{UP_REQUEST}/application~1json/prefixEncoding"),
                    &ignored("prefixEncoding", "application/json")
                ),
                diagnostic(
                    CODE_ENCODING_IGNORED,
                    Severity::Warning,
                    &format!("{UP_REQUEST}/application~1json/itemEncoding"),
                    &ignored("itemEncoding", "application/json")
                ),
                diagnostic(
                    CODE_ENCODING_CONFLICT,
                    Severity::Error,
                    &format!("{UP_REQUEST}/application~1x-www-form-urlencoded/itemEncoding"),
                    "'itemEncoding' must not appear beside 'encoding' and is ignored"
                ),
                diagnostic(
                    CODE_ENCODING_IGNORED,
                    Severity::Warning,
                    &format!("{UP_RESPONSE}/text~1plain/prefixEncoding"),
                    &ignored("prefixEncoding", "text/plain")
                ),
            ])
        );
        for media in [
            request_media(&ir, "application/json"),
            response_media(&ir, "text/plain"),
        ] {
            assert_eq!(encoding_tree(media), Vec::<String>::new());
        }
        assert_eq!(
            encoding_tree(request_media(&ir, "application/x-www-form-urlencoded")),
            ["/encoding/a text/plain"]
        );
    }

    #[test]
    fn encoding_beside_positional_encodings_keeps_encoding() {
        let (_temp, ir, sink) = parse_value(&encoding_document(
            "3.2.0",
            json!({
                "multipart/form-data": {
                    "encoding": { "a": { "contentType": "text/plain" } },
                    "prefixEncoding": [{}],
                    "itemEncoding": {}
                },
                "multipart/mixed": { "prefixEncoding": [{
                    "contentType": "multipart/form-data",
                    "encoding": { "b": {} },
                    "itemEncoding": {}
                }] },
                "multipart/related": { "encoding": { "c": {} }, "itemEncoding": {} }
            }),
            json!({}),
        ));
        let conflict =
            |field: &str| format!("'{field}' must not appear beside 'encoding' and is ignored");
        assert_eq!(
            sorted_diagnostics(&sink),
            sorted(vec![
                diagnostic(
                    CODE_ENCODING_CONFLICT,
                    Severity::Error,
                    &format!("{UP_REQUEST}/multipart~1form-data/prefixEncoding"),
                    &conflict("prefixEncoding")
                ),
                diagnostic(
                    CODE_ENCODING_CONFLICT,
                    Severity::Error,
                    &format!("{UP_REQUEST}/multipart~1form-data/itemEncoding"),
                    &conflict("itemEncoding")
                ),
                diagnostic(
                    CODE_ENCODING_CONFLICT,
                    Severity::Error,
                    &format!("{UP_REQUEST}/multipart~1mixed/prefixEncoding/0/itemEncoding"),
                    &conflict("itemEncoding")
                ),
                diagnostic(
                    CODE_ENCODING_CONFLICT,
                    Severity::Error,
                    &format!("{UP_REQUEST}/multipart~1related/itemEncoding"),
                    &conflict("itemEncoding")
                ),
                diagnostic(
                    CODE_ENCODING_IGNORED,
                    Severity::Warning,
                    &format!("{UP_REQUEST}/multipart~1related/encoding"),
                    "'encoding' by name is not supported on 'multipart/related', since oasts matches parts by name only under multipart/form-data, and is ignored"
                ),
            ])
        );
        assert_eq!(
            encoding_tree(request_media(&ir, "multipart/form-data")),
            ["/encoding/a text/plain"]
        );
        assert_eq!(
            encoding_tree(request_media(&ir, "multipart/mixed")),
            [
                "/prefixEncoding/0 multipart/form-data",
                "/prefixEncoding/0/encoding/b -"
            ]
        );
        assert_eq!(
            encoding_tree(request_media(&ir, "multipart/related")),
            Vec::<String>::new()
        );
    }

    #[test]
    fn nested_encodings_apply_only_to_a_multipart_part() {
        let (_temp, ir, sink) = parse_value(&encoding_document(
            "3.2.0",
            json!({ "multipart/form-data": { "encoding": {
                "json": { "contentType": "application/json", "prefixEncoding": [] },
                "plain": { "encoding": {} },
                "form": {
                    "contentType": "application/x-www-form-urlencoded",
                    "encoding": {},
                    "itemEncoding": {}
                },
                "any": { "contentType": "*/*", "prefixEncoding": [{ "contentType": "text/plain" }] },
                "anyForm": { "contentType": "*/*", "encoding": { "x": {} } },
                "both": { "contentType": "application/json", "encoding": {}, "prefixEncoding": [] }
            } } }),
            json!({}),
        ));
        let encoding = format!("{UP_REQUEST}/multipart~1form-data/encoding");
        let not_multipart = |field: &str| {
            format!(
                "nested '{field}' applies only to a part whose contentType is a multipart media type and is ignored"
            )
        };
        assert_eq!(
            sorted_diagnostics(&sink),
            sorted(vec![
                diagnostic(
                    CODE_ENCODING_IGNORED,
                    Severity::Warning,
                    &format!("{encoding}/json/prefixEncoding"),
                    &not_multipart("prefixEncoding")
                ),
                diagnostic(
                    CODE_ENCODING_IGNORED,
                    Severity::Warning,
                    &format!("{encoding}/plain/encoding"),
                    &not_multipart("encoding")
                ),
                diagnostic(
                    CODE_ENCODING_IGNORED,
                    Severity::Warning,
                    &format!("{encoding}/form/encoding"),
                    "nested 'encoding' on an application/x-www-form-urlencoded part is not supported and is ignored"
                ),
                diagnostic(
                    CODE_ENCODING_CONFLICT,
                    Severity::Error,
                    &format!("{encoding}/form/itemEncoding"),
                    "'itemEncoding' must not appear beside 'encoding' and is ignored"
                ),
                diagnostic(
                    CODE_ENCODING_IGNORED,
                    Severity::Warning,
                    &format!("{encoding}/both/encoding"),
                    &not_multipart("encoding")
                ),
                diagnostic(
                    CODE_ENCODING_CONFLICT,
                    Severity::Error,
                    &format!("{encoding}/both/prefixEncoding"),
                    "'prefixEncoding' must not appear beside 'encoding' and is ignored"
                ),
            ])
        );
        assert_eq!(
            encoding_tree(request_media(&ir, "multipart/form-data")),
            [
                "/encoding/json application/json",
                "/encoding/plain -",
                "/encoding/form application/x-www-form-urlencoded",
                "/encoding/any */*",
                "/encoding/any/prefixEncoding/0 text/plain",
                "/encoding/anyForm */*",
                "/encoding/anyForm/encoding/x -",
                "/encoding/both application/json",
            ]
        );
    }

    #[test]
    fn rfc6570_fields_decide_whether_nested_encodings_apply() {
        let (_temp, ir, sink) = parse_value(&encoding_document(
            "3.2.0",
            json!({
                "multipart/form-data": { "encoding": { "styled": {
                    "style": "form",
                    "contentType": "multipart/mixed",
                    "prefixEncoding": []
                } } },
                "application/x-www-form-urlencoded": { "encoding": { "exploded": {
                    "explode": true,
                    "contentType": "multipart/mixed",
                    "encoding": {}
                } } },
                "multipart/mixed": { "prefixEncoding": [{
                    "style": "form",
                    "contentType": "multipart/mixed",
                    "itemEncoding": { "contentType": "image/png" }
                }] }
            }),
            json!({}),
        ));
        let ignored = |field: &str| {
            format!(
                "nested '{field}' is ignored because 'style', 'explode' or 'allowReserved' makes this part's contentType ignored"
            )
        };
        assert_eq!(
            sorted_diagnostics(&sink),
            sorted(vec![
                diagnostic(
                    CODE_ENCODING_IGNORED,
                    Severity::Warning,
                    &format!("{UP_REQUEST}/multipart~1form-data/encoding/styled/prefixEncoding"),
                    &ignored("prefixEncoding")
                ),
                diagnostic(
                    CODE_ENCODING_IGNORED,
                    Severity::Warning,
                    &format!(
                        "{UP_REQUEST}/application~1x-www-form-urlencoded/encoding/exploded/encoding"
                    ),
                    &ignored("encoding")
                ),
                diagnostic(
                    CODE_ENCODING_IGNORED,
                    Severity::Warning,
                    &format!("{UP_REQUEST}/multipart~1mixed/prefixEncoding/0/style"),
                    "'style' does not apply to a part encoded by position outside multipart/form-data and is ignored"
                ),
            ])
        );
        assert_eq!(
            encoding_tree(request_media(&ir, "multipart/mixed")),
            [
                "/prefixEncoding/0 multipart/mixed",
                "/prefixEncoding/0/itemEncoding image/png"
            ]
        );
        assert_eq!(
            encoding_tree(request_media(&ir, "multipart/form-data")),
            ["/encoding/styled multipart/mixed"]
        );
    }

    #[test]
    fn rfc6570_fields_apply_by_position_only_to_form_data() {
        let entry = json!({ "style": "form", "explode": true, "allowReserved": false, "contentType": "text/plain" });
        let (_temp, ir, sink) = parse_value(&encoding_document(
            "3.2.0",
            json!({
                "multipart/mixed": {
                    "prefixEncoding": [entry.clone()],
                    "itemEncoding": { "style": "deepObject" }
                },
                "multipart/form-data": { "prefixEncoding": [entry] }
            }),
            json!({}),
        ));
        let ignored = |field: &str| {
            format!(
                "'{field}' does not apply to a part encoded by position outside multipart/form-data and is ignored"
            )
        };
        let mixed = format!("{UP_REQUEST}/multipart~1mixed");
        assert_eq!(
            sorted_diagnostics(&sink),
            sorted(vec![
                diagnostic(
                    CODE_ENCODING_IGNORED,
                    Severity::Warning,
                    &format!("{mixed}/prefixEncoding/0/style"),
                    &ignored("style")
                ),
                diagnostic(
                    CODE_ENCODING_IGNORED,
                    Severity::Warning,
                    &format!("{mixed}/prefixEncoding/0/explode"),
                    &ignored("explode")
                ),
                diagnostic(
                    CODE_ENCODING_IGNORED,
                    Severity::Warning,
                    &format!("{mixed}/prefixEncoding/0/allowReserved"),
                    &ignored("allowReserved")
                ),
                diagnostic(
                    CODE_ENCODING_IGNORED,
                    Severity::Warning,
                    &format!("{mixed}/itemEncoding/style"),
                    &ignored("style")
                ),
            ])
        );
        let rfc6570 = |encoding: &EncodingObject| {
            (
                encoding.style,
                encoding.explode,
                encoding.allow_reserved_explicit,
            )
        };
        let mixed = request_media(&ir, "multipart/mixed");
        assert_eq!(rfc6570(&mixed.prefix_encodings[0]), (None, None, false));
        assert_eq!(
            mixed.prefix_encodings[0].content_type,
            Some(vec!["text/plain".to_owned()])
        );
        assert_eq!(
            rfc6570(mixed.item_encoding.as_deref().expect("item encoding")),
            (None, None, false)
        );
        assert_eq!(
            rfc6570(&request_media(&ir, "multipart/form-data").prefix_encodings[0]),
            (Some(ParamStyle::Form), Some(true), true)
        );
    }

    #[test]
    fn encoding_by_name_applies_only_to_multipart_that_can_be_form_data() {
        let (_temp, ir, sink) = parse_value(&encoding_document(
            "3.2.0",
            json!({
                "multipart/mixed": { "encoding": { "a": {} } },
                "multipart/form-data": { "encoding": { "part": {
                    "contentType": "multipart/related",
                    "encoding": { "x": {} }
                } } }
            }),
            json!({ "multipart/*": { "encoding": { "a": { "contentType": "text/plain" } } } }),
        ));
        assert_eq!(
            sorted_diagnostics(&sink),
            sorted(vec![
                diagnostic(
                    CODE_ENCODING_IGNORED,
                    Severity::Warning,
                    &format!("{UP_REQUEST}/multipart~1mixed/encoding"),
                    "'encoding' by name is not supported on 'multipart/mixed', since oasts matches parts by name only under multipart/form-data, and is ignored"
                ),
                diagnostic(
                    CODE_ENCODING_IGNORED,
                    Severity::Warning,
                    &format!("{UP_REQUEST}/multipart~1form-data/encoding/part/encoding"),
                    "'encoding' by name is not supported on a multipart part other than multipart/form-data, since oasts matches parts by name only under multipart/form-data, and is ignored"
                ),
            ])
        );
        assert_eq!(
            encoding_tree(request_media(&ir, "multipart/mixed")),
            Vec::<String>::new()
        );
        assert_eq!(
            encoding_tree(request_media(&ir, "multipart/form-data")),
            ["/encoding/part multipart/related"]
        );
        assert_eq!(
            encoding_tree(response_media(&ir, "multipart/*")),
            ["/encoding/a text/plain"]
        );
    }

    #[test]
    fn malformed_positional_encodings_are_shape_errors() {
        let (_temp, ir, sink) = parse_value(&encoding_document(
            "3.2.0",
            json!({
                "multipart/mixed": {
                    "prefixEncoding": [1, { "contentType": "text/plain" }],
                    "itemEncoding": []
                },
                "multipart/form-data": { "encoding": { "file": {
                    "contentType": "multipart/mixed",
                    "prefixEncoding": "x"
                } } }
            }),
            json!({
                "multipart/mixed": { "prefixEncoding": {} },
                "multipart/form-data": { "encoding": { "a": {
                    "contentType": "multipart/form-data",
                    "encoding": []
                } } }
            }),
        ));
        assert_eq!(
            sorted_diagnostics(&sink),
            sorted(vec![
                diagnostic(
                    CODE_SHAPE,
                    Severity::Error,
                    &format!("{UP_REQUEST}/multipart~1mixed/prefixEncoding/0"),
                    "prefixEncoding entry must be an object"
                ),
                diagnostic(
                    CODE_SHAPE,
                    Severity::Error,
                    &format!("{UP_REQUEST}/multipart~1mixed/itemEncoding"),
                    "itemEncoding must be an object"
                ),
                diagnostic(
                    CODE_SHAPE,
                    Severity::Error,
                    &format!("{UP_REQUEST}/multipart~1form-data/encoding/file/prefixEncoding"),
                    "prefixEncoding must be an array"
                ),
                diagnostic(
                    CODE_SHAPE,
                    Severity::Error,
                    &format!("{UP_RESPONSE}/multipart~1mixed/prefixEncoding"),
                    "prefixEncoding must be an array"
                ),
                diagnostic(
                    CODE_SHAPE,
                    Severity::Error,
                    &format!("{UP_RESPONSE}/multipart~1form-data/encoding/a/encoding"),
                    "encoding must be an object"
                ),
            ])
        );
        let mixed = request_media(&ir, "multipart/mixed");
        assert_eq!(
            encoding_tree(mixed),
            ["/prefixEncoding/0 -", "/prefixEncoding/1 text/plain"]
        );
        assert!(mixed.item_encoding.is_none());
        assert_eq!(
            encoding_tree(request_media(&ir, "multipart/form-data")),
            ["/encoding/file multipart/mixed"]
        );
    }

    #[test]
    fn a_multipart_item_schema_streams_the_parts_of_a_request_body_or_response() {
        let (_temp, ir, sink) = parse_value(&json!({
            "openapi": "3.2.0",
            "paths": { "/up": { "post": {
                "parameters": [{
                    "name": "all",
                    "in": "querystring",
                    "content": { "multipart/mixed": { "itemSchema": {} } }
                }],
                "requestBody": { "content": {
                    "multipart/mixed": { "itemSchema": {} },
                    "multipart/related": { "schema": { "type": "array" } },
                    "multipart/*": { "itemSchema": {} }
                } },
                "responses": { "200": { "description": "ok", "content": {
                    "multipart/form-data": { "itemSchema": {} },
                    "application/json": { "itemSchema": {} }
                } } }
            } } }
        }));
        let framing = |media: &MediaType| (media.essence.clone(), media.sequence.clone());
        assert_eq!(
            [
                framing(request_media(&ir, "multipart/mixed")),
                framing(request_media(&ir, "multipart/related")),
                framing(request_media(&ir, "multipart/*")),
                framing(response_media(&ir, "multipart/form-data")),
                framing(response_media(&ir, "application/json")),
                framing(
                    &ir.operations[0]
                        .querystring
                        .as_ref()
                        .expect("querystring")
                        .media
                ),
            ],
            [
                ("multipart/mixed".to_owned(), Some(Sequence::Multipart)),
                ("multipart/related".to_owned(), None),
                ("multipart/*".to_owned(), None),
                ("multipart/form-data".to_owned(), Some(Sequence::Multipart)),
                ("application/json".to_owned(), None),
                ("multipart/mixed".to_owned(), None),
            ]
        );
        assert_eq!(
            sorted_diagnostics(&sink),
            [
                diagnostic(
                    CODE_ITEM_SCHEMA_IGNORED,
                    Severity::Warning,
                    "/paths/~1up/post/parameters/0/content/multipart~1mixed/itemSchema",
                    "'itemSchema' is not supported on 'multipart/mixed' and is ignored"
                ),
                diagnostic(
                    CODE_ITEM_SCHEMA_IGNORED,
                    Severity::Warning,
                    "/paths/~1up/post/requestBody/content/multipart~1*/itemSchema",
                    "'itemSchema' is not supported on 'multipart/*' and is ignored"
                ),
                diagnostic(
                    CODE_ITEM_SCHEMA_IGNORED,
                    Severity::Warning,
                    "/paths/~1up/post/responses/200/content/application~1json/itemSchema",
                    "'itemSchema' is not supported on 'application/json' and is ignored"
                ),
            ]
        );
        let (_temp, ir, sink) = parse_value(&encoding_document(
            "3.1.1",
            json!({ "multipart/mixed": { "itemSchema": {} } }),
            json!({}),
        ));
        assert_eq!(request_media(&ir, "multipart/mixed").sequence, None);
        assert_eq!(
            sorted_diagnostics(&sink),
            [diagnostic(
                CODE_UNSUPPORTED,
                Severity::Warning,
                &format!("{UP_REQUEST}/multipart~1mixed/itemSchema"),
                "media type 'itemSchema' requires OpenAPI 3.2 and is ignored"
            )]
        );
    }

    #[test]
    fn a_prefix_encoding_beside_a_multipart_item_schema_is_ignored() {
        let streamed = json!({
            "multipart/byteranges": {
                "itemSchema": {},
                "prefixEncoding": [{ "contentType": "text/plain" }],
                "itemEncoding": { "contentType": "video/mp4" }
            }
        });
        let (_temp, ir, sink) =
            parse_value(&encoding_document("3.2.0", streamed.clone(), streamed));
        let message = "'prefixEncoding' does not apply beside 'itemSchema', whose every streamed part is encoded by 'itemEncoding', and is ignored";
        assert_eq!(
            sorted_diagnostics(&sink),
            [
                diagnostic(
                    CODE_ENCODING_IGNORED,
                    Severity::Warning,
                    &format!("{UP_REQUEST}/multipart~1byteranges/prefixEncoding"),
                    message
                ),
                diagnostic(
                    CODE_ENCODING_IGNORED,
                    Severity::Warning,
                    &format!("{UP_RESPONSE}/multipart~1byteranges/prefixEncoding"),
                    message
                ),
            ]
        );
        for media in [
            request_media(&ir, "multipart/byteranges"),
            response_media(&ir, "multipart/byteranges"),
        ] {
            assert_eq!(encoding_tree(media), ["/itemEncoding video/mp4"]);
            assert_eq!(media.sequence, Some(Sequence::Multipart));
        }
        // Without `itemSchema` the same `prefixEncoding` applies.
        let positional = json!({
            "multipart/byteranges": {
                "schema": { "type": "array" },
                "prefixEncoding": [{ "contentType": "text/plain" }]
            }
        });
        let (_temp, ir, sink) = parse_value(&encoding_document("3.2.0", positional, json!({})));
        assert_eq!(sorted_diagnostics(&sink), []);
        assert_eq!(
            encoding_tree(request_media(&ir, "multipart/byteranges")),
            ["/prefixEncoding/0 text/plain"]
        );
    }

    #[test]
    fn a_referenced_media_type_parses_its_positional_encodings_where_it_is_named() {
        let (_temp, ir, sink) = parse_value(&json!({
            "openapi": "3.2.0",
            "paths": { "/up": { "post": {
                "requestBody": { "content": {
                    "multipart/mixed": { "$ref": "#/components/mediaTypes/Parts" }
                } },
                "responses": { "200": { "description": "ok", "content": {
                    "multipart/mixed": { "$ref": "#/components/mediaTypes/Parts" }
                } } }
            } } },
            "components": { "mediaTypes": { "Parts": {
                "prefixEncoding": [{ "style": "form", "contentType": "text/plain" }]
            } } }
        }));
        assert_eq!(
            sorted_diagnostics(&sink),
            [diagnostic(
                CODE_ENCODING_IGNORED,
                Severity::Warning,
                "/components/mediaTypes/Parts/prefixEncoding/0/style",
                "'style' does not apply to a part encoded by position outside multipart/form-data and is ignored"
            )]
        );
        for media in [
            request_media(&ir, "multipart/mixed"),
            response_media(&ir, "multipart/mixed"),
        ] {
            assert_eq!(
                media.prefix_encodings[0].source.json_pointer,
                "/components/mediaTypes/Parts/prefixEncoding/0"
            );
            assert_eq!(
                media.prefix_encodings[0].content_type,
                Some(vec!["text/plain".to_owned()])
            );
        }
    }
}
