//! Client artifact planning over the normalized OpenAPI IR.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

use foldhash::{HashMap, HashMapExt, HashSet, HashSetExt};
use serde_json::Value;

use crate::config::{DeepObjectEncoding, ResolvedBaseUrl, ResolvedConfig, UncheckedPolicy};
use crate::diag::{Diagnostic, DiagnosticSink, Severity};
use crate::headers::forbidden_request_header_name;
use crate::ir::{
    AdditionalProperties, ArrayConstraints, EncodingHeader, EncodingObject, Ir, MediaType,
    NamedSecurityScheme, OAuthFlow, OasVersion, Operation, ParamLocation, ParamStyle,
    PrimitiveType, QuerystringParam, ResponseStatus, SchemaMeta, SchemaNode, SecKind,
    SecurityRequirement, Sequence, ServerEntry, SourceRef, TupleRest, ValidationApplicators,
};
use crate::loader::append_pointer;
use crate::media::{MediaRangeKind, is_json, media_essence};
pub use crate::param_serialization::{HelperId, ResolvedParameterSerialization};
use crate::param_serialization::{
    parameter_requires_caller_serialization, resolve_parameter_serialization,
};
pub use crate::response_media::ResponseMediaKind as DecoderClass;
#[cfg(test)]
use crate::response_media::response_status_name;
use crate::response_media::{
    FormDataNamer, MultipartItemChecks, MultipartLayout, ResponseMediaProjector,
    ResponseSchemaProjection, array_form_data_rule, classify_response_media,
    diagnose_operation_response_media, diagnose_unchecked_raw_streams, media_stream_kind,
    stream_form_data_rule, xml_requires_structural_mapping,
};
pub use crate::response_media::{SequenceKind, StreamKind};
use crate::semantic::Analyzed;

const CODE_DEEP_OBJECT_FALSE_EXPLODE: &str = "OASTS5005";
const CODE_CONTENT_CALLER_SERIALIZED: &str = "OASTS5006";
/// An `in: cookie` parameter declaring `explode: false`, in the form or the cookie style. A non-exploded value joins with `,`, which a Cookie header cannot carry unencoded, so OAS 3.2 §4.12.2.2 makes the combination invalid.
const CODE_COOKIE_FALSE_EXPLODE: &str = "OASTS5007";
/// An OpenAPI 3.2 `form` cookie parameter whose schema admits or may admit an array or an object and that declares `allowReserved: true`. The flag is ignored, because the Cookie header cannot carry the list separator raw and an encoded one is indistinguishable from a value's own comma.
const CODE_COOKIE_COLLECTION_ALLOW_RESERVED_IGNORED: &str = "OASTS5008";
/// A query API key reachable from an operation whose querystring is not form-urlencoded. The key is appended to the query string as `&name=value`, after which the query string is no longer the value its media type describes.
const CODE_QUERY_KEY_AFTER_QUERYSTRING: &str = "OASTS5009";
const CODE_FORM_SCHEMA_PROPERTIES: &str = "OASTS5106";
const CODE_URLENCODED_CONTENT_TYPE_IGNORED: &str = "OASTS5109";
const CODE_MULTIPART_30_STYLE_IGNORED: &str = "OASTS5111";
const CODE_MULTIPART_STYLE_UNDEFINED: &str = "OASTS5112";
const CODE_FORM_SCHEMA_UNCONSTRAINED: &str = "OASTS5113";
/// A multipart response part whose Encoding Object declares a `text/*` contentType although its schema admits no string, so the part keeps the decoding its schema implies.
const CODE_RESPONSE_PART_CONTENT_TYPE_IGNORED: &str = "OASTS5114";
/// A part header of an OpenAPI 3.2 multipart body encoded by position that is never sent, because its name, its schema or the way it is declared cannot give a header value.
const CODE_PART_HEADER_NEVER_EMITTED: &str = "OASTS5115";
/// OpenAPI 3.2 `prefixEncoding` or `itemEncoding` on a multipart request body or response that is not encoded or decoded by position, or nested Encoding Object fields on a multipart part that does not nest, so they describe no part.
const CODE_POSITIONAL_ENCODING_IGNORED: &str = "OASTS5116";
/// A request body key that declares a `boundary` parameter although oasts frames its bytes: a `multipart/form-data` key, or an OpenAPI 3.2 multipart key encoded by position. The multipart encoder chooses the boundary its bytes use, so the declared one is never sent.
const CODE_MULTIPART_BOUNDARY_IGNORED: &str = "OASTS5117";
/// By-name `encoding`, and RFC 6570 fields on an array or object value, on OpenAPI 3.2 array-modelled `multipart/form-data`, which encoding by position ignores.
const CODE_ARRAY_FORM_DATA_ENCODING_IGNORED: &str = "OASTS5118";
/// A multipart request body no call can send: an OpenAPI 3.2 body encoded by position, streamed or nested whose schema admits no part, or whose every body needs a part admitting only null, which the client never sends, or a `multipart/form-data` body encoded by name, in any version, with a required part admitting only null.
const CODE_MULTIPART_BODY_UNSENDABLE: &str = "OASTS5119";
/// A multipart part declaring a concrete `multipart/*` media type without the nested fields that frame its parts, which is carried as bytes instead.
const CODE_MULTIPART_PART_UNFRAMED: &str = "OASTS5120";
/// An OpenAPI 3.2 request body encoded by position, or nested, that the client can send but whose schema no body the client can send satisfies: a part count no array meets, or a part every body needs admitting no value.
const CODE_POSITIONAL_BODY_UNSATISFIABLE: &str = "OASTS5121";
/// An OpenAPI 3.2 multipart response streamed by `itemSchema` whose key differs from another streamed key of the same response only by its `boundary` parameter, so the client selects the other entry for it.
const CODE_STREAM_KEY_SHADOWED_BY_BOUNDARY: &str = "OASTS5208";
/// An OpenAPI 3.2 multipart response decoded by position, nested or streamed whose schema no body the client can decode satisfies: a part count no array meets, a part every body needs admitting no value, or a part decoded as text admitting only null, which a text part never decodes to.
const CODE_RESPONSE_BODY_UNSATISFIABLE: &str = "OASTS5209";
const CODE_OAUTH2_EMPTY_FLOWS: &str = "OASTS5403";
const CODE_OAUTH2_FLOW_REQUIRED_URL: &str = "OASTS5404";
const CODE_OAUTH2_FLOW_URL: &str = "OASTS5405";
const CODE_OPENID_CONNECT_URL: &str = "OASTS5407";
const CODE_OAUTH2_REQUIREMENT_SCOPE: &str = "OASTS5408";
const CODE_NON_OAUTH_REQUIREMENT_SCOPES: &str = "OASTS5409";
const CODE_HTTP_SCHEME_TOKEN: &str = "OASTS5411";
const JSON_PART_MEDIA: &str = "application/json";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClientModel {
    pub operations: Vec<OperationPlan>,
    pub base_url_required: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OperationPlan {
    pub operation_index: usize,
    pub param_plans: Vec<ParameterPlan>,
    pub querystring_plan: Option<QuerystringPlan>,
    pub body_plan: Option<BodyPlan>,
    pub response_table: Vec<ResponsePlan>,
    pub accept: Option<String>,
    pub base_url: BaseUrlPlan,
    /// Effective security as an ordered list of OR alternatives; an empty inner
    /// alternative is the anonymous `{}` option and is preserved in place.
    pub auth_plan: Vec<AuthAlternative>,
    pub credential_headers: Vec<String>,
    /// The cookie API keys the effective security reaches, listed only for an operation with a `style: cookie` parameter, whose object keys the transport keeps from naming one.
    pub credential_cookies: Vec<String>,
}

/// One security OR alternative: the AND-set of scheme uses a caller satisfies together.
/// Empty represents the anonymous `{}` alternative.
pub type AuthAlternative = Vec<AuthSchemeUse>;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AuthSchemeUse {
    pub name: String,
    pub kind: AuthKind,
    pub scopes: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AuthKind {
    Basic,
    Bearer,
    HttpScheme {
        scheme: String,
    },
    MutualTls,
    ApiKeyHeader {
        name: String,
    },
    ApiKeyQuery {
        name: String,
    },
    ApiKeyCookie {
        name: String,
    },
    /// OAuth2 and OpenIdConnect both serialize as a bearer token at runtime but keep
    /// distinct kinds so the emitted descriptor preserves provider context.
    OAuth2,
    OpenIdConnect,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParameterPlan {
    pub name: String,
    pub schema: SchemaNode,
    pub resolved: ResolvedParameterSerialization,
    /// The caller supplies a pre-serialized `string`, so the client input type ignores `schema`.
    /// Set for content-sourced parameters whose media type is neither JSON-family nor a
    /// text/plain-over-string passthrough (the OASTS5006 case); every typed case keeps this false.
    pub caller_serialized: bool,
    pub source: SourceRef,
}

/// How an OpenAPI 3.2 `in: querystring` parameter's value becomes the whole URL query string.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QuerystringPlan {
    pub name: String,
    pub required: bool,
    /// The value's schema, which the input type ignores when the value is caller-serialized.
    pub schema: SchemaNode,
    pub encoding: QuerystringEncoding,
    pub source: SourceRef,
}

impl QuerystringPlan {
    /// The caller supplies the query string pre-serialized, so the input is a `string`.
    #[must_use]
    pub fn caller_serialized(&self) -> bool {
        self.encoding == QuerystringEncoding::CallerSerialized
    }
}

/// The serialization a querystring's content media type selects.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum QuerystringEncoding {
    /// `application/x-www-form-urlencoded`: the fields serialize the way a request body of that media type does, its `encoding` map included.
    FormUrlencoded { fields: Vec<FormFieldPlan> },
    /// A JSON-family media type: the JSON text, percent-encoded, is the whole query string.
    Json,
    /// `text/plain` over a string schema: the caller's string, with every character a URL query cannot hold percent-encoded.
    Text,
    /// Any other media type: the caller's pre-serialized string, percent-encoded as one component.
    CallerSerialized,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BodyPlanArm {
    pub media: String,
    pub plan: BodyPlan,
    pub source: SourceRef,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BodyPlan {
    Json {
        media: String,
        schema: Option<SchemaNode>,
        source: SourceRef,
    },
    TopLevelText {
        media: String,
        schema: Option<SchemaNode>,
        source: SourceRef,
    },
    TopLevelBinary {
        media: String,
        schema: Option<SchemaNode>,
        source: SourceRef,
    },
    /// A streaming request body: the caller's byte stream reaches fetch untouched. It carries no
    /// schema on purpose — the bytes are never validated and never transformed, because both are
    /// whole-value operations over a value that does not exist yet at dispatch time, so a schema
    /// here would only invite a check that has no failure branch to report into.
    /// An OpenAPI 3.2 event stream also accepts the events themselves, which `items` then describes: they are framed after dispatch, for the same reason never validated or transformed, and the schema is only what their type renders from.
    TopLevelStream {
        media: String,
        items: Option<StreamItems>,
        source: SourceRef,
    },
    /// An OpenAPI 3.2 JSON Lines or JSON text sequence request body: the caller's items, framed after dispatch, or bytes it already framed. Like a stream, the items are never validated or transformed.
    Sequence {
        media: String,
        items: StreamItems,
        source: SourceRef,
    },
    FormUrlencoded {
        media: String,
        fields: Vec<FormFieldPlan>,
        source: SourceRef,
    },
    Multipart {
        media: String,
        fields: Vec<FormFieldPlan>,
        source: SourceRef,
    },
    /// An OpenAPI 3.2 multipart request body whose array schema orders its parts (§4.14.5.2), `multipart/form-data` included (§4.14.5.3): the caller's array, one part per item, in order.
    PositionalMultipart {
        media: String,
        /// Boxed: a part plan is much larger than any other body plan's fields.
        parts: Box<PositionalPartsPlan>,
        source: SourceRef,
    },
    /// An OpenAPI 3.2 multipart request body streamed by `itemSchema` (§4.14.3.1.1): the caller's items, one part each, framed after dispatch under a random boundary. The one slot is planned as the rest slot of a body encoded by position, and like a sequence's items the parts are never validated or transformed.
    MultipartSequence {
        media: String,
        /// Boxed: a part plan is much larger than any other body plan's fields.
        part: Box<PositionalPartPlan>,
        /// The bytes one part body may hold, by `stream_part_limit`'s rule, which a handler decoding the stream bounds each part by.
        limit: u64,
        source: SourceRef,
    },
    ContentTypeDiscriminated {
        arms: Vec<BodyPlanArm>,
        all_concrete: bool,
    },
}

impl BodyPlan {
    #[must_use]
    pub fn multipart_fields(&self) -> Option<&[FormFieldPlan]> {
        if let Self::Multipart { fields, .. } = self {
            Some(fields)
        } else {
            None
        }
    }

    #[must_use]
    pub fn discriminated_arms(&self) -> Option<(&[BodyPlanArm], bool)> {
        if let Self::ContentTypeDiscriminated { arms, all_concrete } = self {
            Some((arms, *all_concrete))
        } else {
            None
        }
    }

    /// Whether the client calls the request checks of this body's media type `media` (canonical, as `BodyPlanArm::media`): an arm planned as anything but JSON is read through its payload's members, which a test against a `contentType` typed `string` does not narrow to.
    #[must_use]
    pub fn member_checks(&self, media: &str) -> MemberChecks {
        match self.discriminated_arms() {
            Some((arms, false))
                if arms
                    .iter()
                    .find(|arm| arm.media == media)
                    .is_some_and(|arm| !matches!(arm.plan, Self::Json { .. })) =>
            {
                MemberChecks::Declared
            }
            Some(_) | None => MemberChecks::Called,
        }
    }

    /// The plan of this body's media type `media` (canonical, as `BodyPlanArm::media`): the arm's plan of a content-discriminated body, or this plan for a body of one media type.
    fn plan_for(&self, media: &str) -> Option<&Self> {
        match self.discriminated_arms() {
            Some((arms, _)) => arms
                .iter()
                .find(|arm| arm.media == media)
                .map(|arm| &arm.plan),
            None => Some(self),
        }
    }
}

/// Whether the client calls a request body's checks that read the payload's members, those of a form or positional media type.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MemberChecks {
    /// The body's only media type, or one of several that are all concrete: selecting it with `contentType` narrows the payload to its type.
    Called,
    /// A media type not planned as JSON, one of several at least one of which is a range such as `*/*`: every `contentType` is typed `string` and narrows nothing, so the checks are declared for direct use but never called.
    Declared,
}

/// The items an OpenAPI 3.2 sequential request body carries: how they are framed, and the per-item schema their wire type renders from.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StreamItems {
    pub kind: SequenceKind,
    pub schema: SchemaNode,
}

/// The parts of a multipart body encoded by position (OAS 3.2 §4.14.5.2): one part per item of the body array, in order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PositionalPartsPlan {
    /// One slot per leading item: the `prefixItems` entries, extended by `prefixEncoding` entries past them when later items are admitted.
    pub prefix: Vec<PositionalPartPlan>,
    /// The slot of every item after the prefix, or `None` when no item may follow it.
    pub rest: Option<PositionalPartPlan>,
    /// How many leading slots the caller must supply: the `prefixItems` count.
    pub required: usize,
    /// How many parts the body schema's `minItems` asks for, which the caller's tuple type requires as far as it stays readable, and `0` without one.
    pub min_parts: usize,
    /// The body schema's array keywords, `minItems`, `maxItems`, `uniqueItems` and `contains` with `minContains` and `maxContains`, as an array schema over the values of the parts sent, or `None` when it declares none; the slots' own schemas check each value.
    pub checks: Option<SchemaNode>,
}

/// How a positional part gets its Content-Disposition name.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PartNaming {
    /// A part of a multipart body other than `multipart/form-data`, which has no name and is sent with no Content-Disposition.
    Unnamed,
    /// A part of array-modelled `multipart/form-data` whose item schema is an object with exactly one property: the caller's item is `{ [name]: value }`, and the part is named after that property.
    Named(String),
    /// A part of array-modelled `multipart/form-data` whose item schema names no part: the caller's item is an object with exactly one member, whose key names the part.
    Caller,
}

/// One slot of a body encoded by position.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PositionalPartPlan {
    pub naming: PartNaming,
    /// The part's value, planned as a form field's is under `PartPosition::ByPosition`. Its `name` is the property name of a `Named` part and empty otherwise, its `required` says whether the slot is in the required prefix, and an unnamed part never takes a filename, which only a Content-Disposition carries.
    pub value: FormFieldPlan,
    /// The part headers the caller supplies, in declaration order. A part of array-modelled `multipart/form-data` has none: its declared headers are form-data part headers, which the encoder never sends (RFC 7578 §4.8).
    pub headers: Vec<PartHeaderPlan>,
}

/// A part header the caller supplies for a positional part, from its Encoding Object's `headers`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PartHeaderPlan {
    /// The header name as declared, an RFC 9110 token.
    pub name: String,
    pub required: bool,
    /// The value's schema, which admits no object and no array: the value is sent as its string form.
    pub schema: SchemaNode,
}

/// How a multipart part relates to the value it carries (OAS 3.2 §4.14.5).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PartPosition {
    /// Encoding by name (§4.14.5.1): an array-valued property is sent as one part per item, so a part carries one item of it.
    ByName,
    /// Encoding by position (§4.14.5.2): a part carries one whole item of the body array, an array value included, so nothing repeats.
    ByPosition,
}

/// How a form field is framed on the wire, which decides the payloads its admitted media take.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FieldFraming {
    /// A field of a urlencoded body or querystring, which is text.
    Urlencoded,
    /// A part of a `multipart/form-data` body encoded by name, in every OpenAPI version: one payload serves every media type its `contentType` admits.
    ByName,
    /// An OpenAPI 3.2 part that only a multipart body ordered by position, array-modelled `multipart/form-data` or a nested multipart part carries: each admitted media type takes its own payload, so an unconstrained part whose list mixes text and byte media takes a string or an upload by the media the caller picks.
    PerMedia,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FormFieldPlan {
    pub name: String,
    pub required: bool,
    pub schema: SchemaNode,
    pub serialization: FieldSerializationPlan,
    pub wrapper: FieldWrapperPlan,
    /// Whether an array value is repeated as one part per item (`ByName`) or sent as one part (`ByPosition`).
    pub position: PartPosition,
    /// The parts of an OpenAPI 3.2 nested multipart part (§4.15.2), whose body is a multipart body of its own framed under the one `multipart/*` media type its Encoding Object declares; each part of a repeated field nests one item.
    pub nested: Option<NestedPartsPlan>,
    /// How the value's type departs from its schema's, which only an OpenAPI 3.2 part taking a payload per media (`FieldFraming::PerMedia`) does; a part by name keeps the schema's type.
    pub value_type: PartValueType,
    /// The scalar a text payload of this multipart part carries (`ScalarPartKind`), or `None` for a part that carries no scalar text.
    pub scalar: Option<ScalarPartKind>,
    /// The type the receiving side decodes this multipart part to, beside its schema's; the sending side reads `value_type` instead.
    pub decoded: PartDecodedType,
    pub source: SourceRef,
}

/// The scalar values a multipart part carried as text may hold: its schema admits a number, a boolean or both, and no string, array or object, so the part's text is the scalar's own text rather than a string value.
/// A part takes one only where some media type it admits carries text, and the kind applies to that text alone, never to a JSON or byte payload beside it or to part headers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScalarPartKind {
    Number,
    Boolean,
    NumberOrBoolean,
    /// The schema admits only null or nothing, and a text part never decodes to `null`, so no text converts.
    Never,
}

impl ScalarPartKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Number => "number",
            Self::Boolean => "boolean",
            Self::NumberOrBoolean => "number|boolean",
            Self::Never => "never",
        }
    }
}

/// The type a received multipart part decodes to beside its schema's (`FormFieldPlan::decoded`, `MultipartResponseShape::decoded`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PartDecodedType {
    /// The schema's own type.
    Schema,
    /// The schema's type without `null`: the part decodes as text, which never decodes to `null`, its schema admits null and constrains something, and no media type it lists is JSON, under which `null` would parse.
    WithoutNull,
}

/// The type a part's value takes beside its schema's (`FormFieldPlan::value_type`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PartValueType {
    /// The schema's own type.
    Schema,
    /// The schema's type without `null`: the schema admits null and constrains something, and the encoder refuses a null part.
    WithoutNull,
    /// A string: the schema constrains nothing and every media the part admits sends text, such as `*/*` or `application/*`, whose payload is a string.
    Text,
}

/// How a nested multipart part's value is split into the parts of its own body.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NestedPartsPlan {
    /// An array value, one part per item, in order (§4.14.5.2), array-modelled `multipart/form-data` included.
    Positional(Box<PositionalPartsPlan>),
    /// An object value under `multipart/form-data`, one part per property its schema declares, named after it (§4.14.5.1).
    Named(Vec<FormFieldPlan>),
}

impl FormFieldPlan {
    /// Whether this field is sent as an upload handle rather than as its declared schema value.
    /// Such a field renders `Blob | File`, so it carries nothing a codec could convert and nothing
    /// a projector could invert. The type renderer keeps its own `match` arm instead of calling
    /// this, because there it must stay exhaustive over `FieldSerializationPlan`.
    #[must_use]
    pub fn is_binary_upload(&self) -> bool {
        matches!(
            &self.serialization,
            FieldSerializationPlan::Content { media, .. } if media.binary_upload
        )
    }

    /// Whether some media this field admits sends an upload handle: every one for a binary upload, and the byte media alone of a part whose admitted media mix text and bytes (`FieldFraming::PerMedia`).
    #[must_use]
    pub fn admits_upload(&self) -> bool {
        self.upload_media().is_some()
    }

    /// The admitted media and their payloads when some media this field admits sends an upload handle, as `admits_upload` says, so a caller can tell which media do.
    #[must_use]
    pub fn upload_media(&self) -> Option<&PartMediaPlan> {
        match &self.serialization {
            FieldSerializationPlan::Content { media, .. }
                if media.payloads.contains(&PayloadKind::Binary) =>
            {
                Some(media)
            }
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FieldSerializationPlan {
    Style {
        style: ParamStyle,
        explode: bool,
        allow_reserved: bool,
        encoding_source: SourceRef,
    },
    Content {
        media: PartMediaPlan,
        encoding_source: Option<SourceRef>,
    },
    /// A multipart part whose schema admits both a value with a text form and an object or an array (`PartForms::Mixed`), sent by its value: an object or an array as JSON under its JSON media and any other value as text under its text media, so its sender never selects the media, never sends bytes and never wraps it.
    ByValue {
        media: ByValueMedia,
        encoding_source: Option<SourceRef>,
    },
}

/// The two media types a part sent by its value (`FieldSerializationPlan::ByValue`) is written under.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ByValueMedia {
    /// The text media a value with a text form is sent under: the one `text/*` media type its Encoding Object declares, or `text/plain` when it declares none.
    pub text: String,
    /// The JSON media an object or an array is sent under.
    pub json: String,
}

impl FieldSerializationPlan {
    #[must_use]
    pub fn content_media(&self) -> Option<&PartMediaPlan> {
        if let Self::Content { media, .. } = self {
            Some(media)
        } else {
            None
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PartMediaPlan {
    pub values: Vec<String>,
    /// Wire payload kind per admitted media type, index-aligned with `values`. Both the urlencoded
    /// and multipart body descriptors consume it: the runtime picks the caller-selected admitted
    /// media and indexes `payloads[selected.index]`, so one classification keeps the emitted part
    /// Content-Type and the body serialization in agreement for that exact media.
    pub payloads: Vec<PayloadKind>,
    pub all_concrete: bool,
    pub binary_upload: bool,
    pub declared: bool,
    /// Which admitted media types are concrete `multipart/*` types whose body the caller frames (`caller_framed_multipart_media`), index-aligned with `values`, or empty when none is: the caller names the boundary of that body in the part's `contentType`.
    pub caller_boundary: Vec<bool>,
}

/// How a content-based form field is serialized onto the wire for one admitted media type.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PayloadKind {
    Json,
    Text,
    Binary,
}

impl PayloadKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Text => "text",
            Self::Binary => "binary",
        }
    }
}

/// Records a step into an array's `items` for the media classifiers, guarding the cross-hop ref
/// cycle that `resolve_schema`'s per-call seen-set cannot span. A schema-position cycle such as
/// `Tree: {type: array, items: $ref Tree}` resolves one hop at a time, so without a set that
/// outlives the recursion the classifiers descend until the stack overflows and aborts the host
/// process (an uncatchable SIGABRT through napi). Returns `false` on a revisited ref target,
/// routing the caller to its terminal fallback arm; a non-ref item never cycles and always
/// proceeds. Mirrors the ref-target set threaded through `schema_is_array`.
fn enter_array_items(items: &SchemaNode, visited: &mut HashSet<(String, String)>) -> bool {
    match items {
        SchemaNode::Ref { target, .. } => {
            visited.insert((target.source_id.clone(), target.json_pointer.clone()))
        }
        _ => true,
    }
}

/// Classifies the wire payload kind for one admitted media type of a content-based form field.
///
/// Follows the OAS 3.1.1 Encoding Object default `contentType` table: `object` → application/json,
/// `string` + `contentEncoding` (and other binary defaults) → octet-stream, other primitives →
/// text/plain. An explicitly declared media type overrides the default and is classified here by
/// its essence: `application/json` and `+json` suffixes are JSON, `text/*` is text, and every other
/// concrete or wildcard media falls back to the schema shape (object/tuple → JSON, arrays by their
/// ref-resolved items — mirroring `default_part_media` — else text). The caller seeds `visited`; a
/// ref-cyclic array bottoms out at the text fallback.
/// A positional part (`PartPosition::ByPosition`) carries a whole array, so an array is JSON there rather than classified by its items.
fn content_payload_kind(
    resolved: &SchemaNode,
    media_value: &str,
    position: PartPosition,
    projector: &PrimitiveDomainProjector<'_>,
    visited: &mut HashSet<(String, String)>,
) -> PayloadKind {
    let essence = media_essence(media_value);
    if essence == "application/json" || essence.ends_with("+json") {
        return PayloadKind::Json;
    }
    if essence.starts_with("text/") {
        return PayloadKind::Text;
    }
    match resolved {
        SchemaNode::Object { .. } | SchemaNode::Tuple { .. } => PayloadKind::Json,
        // A positional part carries the whole array, which the default table sends as JSON.
        SchemaNode::Array { .. } if position == PartPosition::ByPosition => PayloadKind::Json,
        SchemaNode::Array { items, .. } if enter_array_items(items, visited) => {
            let items = projector.resolve_schema(items).unwrap_or(items);
            content_payload_kind(items, media_value, position, projector, visited)
        }
        _ => PayloadKind::Text,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FieldWrapperPlan {
    pub wrapped: bool,
    pub content_type_literal: bool,
    pub filename: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResponsePlan {
    pub match_key: String,
    pub kind: ResponseMatchKind,
    pub media: Vec<ResponseMediaPlan>,
    pub payload: PayloadDisposition,
    pub content_type_discriminated: bool,
    /// Whether the response declares at least one header — independent of `payload`, since a
    /// header applies to the response regardless of whether it carries a body. Drives the client
    /// emitter's `meta.headers` narrowing and, when response validation is bound, its header
    /// validator call.
    pub has_headers: bool,
    pub source: SourceRef,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResponseMatchKind {
    Exact,
    Range,
    Default,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResponseMediaPlan {
    /// Canonical full media type or range as the document declares it (sorted parameters included), which the entry's names are built from, as the validators and Zod artifacts build the names of the same entry.
    pub media: String,
    /// The key the runtime's most-specific selection and the emitted `contentType` discriminant literal use, so parameter-differing keys stay distinct arms: `media`, except that an OpenAPI 3.2 multipart stream leaves out a declared `boundary` (`stream_content_type`).
    pub content_type: String,
    /// Whether the declared key is a concrete media type or a range, which orders it in the `Accept` header.
    pub(crate) range_kind: MediaRangeKind,
    pub decoder: DecoderClass,
    /// The entry's declared schema, always the IR node — an absent `schema` keyword leaves the IR's
    /// unconstrained default here rather than erasing it, so the client renders the same payload
    /// type the types artifact does for that entry.
    pub schema: SchemaNode,
    /// Per-part decoding plan, present exactly when `decoder` is `Multipart` (decoded by name) or `MultipartPositional` (decoded by position). Both the emitted
    /// descriptor and the emitted payload type read it, so the bytes the runtime produces and the
    /// type the caller sees are derived from one classification.
    pub multipart: Option<MultipartResponsePlan>,
    pub streaming_marked: bool,
    pub source: SourceRef,
}

/// How one property of a decoded `multipart/form-data` response object is produced from its part.
///
/// The kind is fixed at generation time from the declared schema rather than sniffed from the wire,
/// because the decoded value has to inhabit the TypeScript type that same schema renders. The
/// classification mirrors the request encoder's (`default_part_media` + `content_payload_kind`) so
/// a round trip through both directions agrees on what a part carries.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MultipartResponsePayload {
    Json,
    Text,
    Binary,
    /// The schema constrains nothing, so the property's type is `unknown` and there is no shape to
    /// classify from. The part's own `Content-Type` decides at runtime, defaulting to `text/plain`
    /// (RFC 7578 §4.4). This is the one place the wire, not the description, picks the decoding.
    Wire,
    /// An OpenAPI 3.2 part that constrains nothing, decoded by position or nested, whose Encoding Object admits both text and byte media (`FieldFraming::PerMedia`): each part decodes under the declared media its own Content-Type matches, as `MultipartResponseShape::selected` lists them.
    /// So does a constrained OpenAPI 3.2 part whose text decodes to a value it admits, a string or the number or boolean its `MultipartResponseShape::scalar` kind converts the text to, and whose Encoding Object lists both a JSON and a non-JSON media type, in any position (`json_text_media_payloads`).
    Selected,
}

impl MultipartResponsePayload {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Text => "text",
            Self::Binary => "binary",
            Self::Wire => "wire",
            Self::Selected => "selected",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MultipartResponseShape {
    pub payload: MultipartResponsePayload,
    /// The declared schema is an array, so every part carrying this name contributes one element in
    /// wire order and a single occurrence still decodes to a one-element array. One level deep,
    /// exactly like the request encoder's `repeated`.
    pub repeated: bool,
    /// The schema the property's TypeScript type renders from — the array itself when `repeated`,
    /// since the array type is already what the caller receives.
    pub schema: SchemaNode,
    /// How an OpenAPI 3.2 nested multipart part (§4.15.2) splits into the parts of its own body, where its Encoding Object declares nesting; `payload` is then not read. A repeated property nests each part.
    pub nested: Option<MultipartResponsePlan>,
    /// Each media type the part's Encoding Object admits with the payload a part received under it decodes to, when `payload` is `Selected`, and empty otherwise.
    pub selected: Vec<(String, PayloadKind)>,
    /// The scalar a part decoded as text, or under its text media when `payload` is `Selected`, carries (`ScalarPartKind`), or `None` for a part that does not decode as scalar text.
    pub scalar: Option<ScalarPartKind>,
    /// The type the part decodes to beside its schema's (`PartDecodedType`), one item of it for a part repeated by name.
    pub decoded: PartDecodedType,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MultipartResponsePartPlan {
    pub name: String,
    pub required: bool,
    pub shape: MultipartResponseShape,
}

/// How the parts of a multipart response decode, by the classification its media type took.
/// Both plans are boxed, because either is much larger than the rest of a media plan, which every other media type carries too.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MultipartResponsePlan {
    /// `multipart/form-data` decoded into an object, each part under the property its Content-Disposition name selects.
    Named(Box<NamedMultipartResponsePlan>),
    /// An OpenAPI 3.2 multipart response decoded by position into an array (§4.14.5.2), array-modelled `multipart/form-data` included (§4.14.5.3).
    Positional(Box<PositionalResponsePlan>),
    /// An OpenAPI 3.2 multipart response streamed part by part by its `itemSchema` (§4.14.3.1.1, §4.15.4.8): every part decodes under `slot`, the rest slot a body decoded by position would have, and a part body longer than `limit` bytes fails the stream.
    Stream {
        slot: Box<PositionalResponsePart>,
        limit: u64,
        /// Whether each part is checked against the item schema (`multipart_item_checked`).
        checked: bool,
        /// Whether a checked part is converted on its own: only where its slot decodes every admitted media type as that media is written, since a JSON part decoded as text keeps its quotes, which no codec reads as the value its item schema describes.
        converts: bool,
    },
}

/// The bytes a streamed multipart part body may hold when its slot sets no bound of its own: 64 MiB.
pub const MULTIPART_STREAM_PART_LIMIT: u64 = 67_108_864;

/// The slots of an OpenAPI 3.2 multipart response decoded by position: part `i` decodes under `prefix[i]` and every later part under `rest`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PositionalResponsePlan {
    /// One slot per leading part: the `prefixItems` entries, extended by `prefixEncoding` entries past them when later parts are admitted.
    pub prefix: Vec<PositionalResponsePart>,
    /// The slot of every part after the prefix, `None` exactly when `closed`.
    pub rest: Option<PositionalResponsePart>,
    /// How many leading parts a response must carry: the `prefixItems` count. Fewer is a decode failure.
    pub required: usize,
    /// Whether no part may follow the prefix (`items: false`), so one that does is a decode failure.
    pub closed: bool,
}

/// One slot of a multipart response decoded by position.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PositionalResponsePart {
    pub naming: PartNaming,
    /// How the part's body decodes, under `PartPosition::ByPosition`, so an array value is one part. For a part of array-modelled `multipart/form-data` the shape is that of its item's single property.
    pub shape: MultipartResponseShape,
    /// The part headers the decoded value surfaces, as raw strings in a `{ body, headers }` wrapper, when its Encoding Object declares any it can carry. A part of array-modelled `multipart/form-data` has none.
    pub headers: Vec<PartHeaderPlan>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NamedMultipartResponsePlan {
    /// Declared properties in schema order; a part's `Content-Disposition` name selects one.
    pub parts: Vec<MultipartResponsePartPlan>,
    /// The shape a part naming no declared property decodes under. Present whatever the schema says
    /// about `additionalProperties`, because an unexpected part is kept and decoded either way —
    /// the same thing a JSON body does with an undeclared member.
    pub additional: MultipartResponseShape,
    /// Whether the declared schema admits undeclared properties, i.e. whether the emitted object
    /// type carries an index signature. Distinct from `additional`, which is the decoding rule.
    pub open: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PayloadDisposition {
    NoPayload,
    StaticBodyless,
    /// The branch carries a body. The per-entry schemas live on `ResponsePlan.media`, which is the
    /// single source of truth for them.
    Payload,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BaseUrlPlan {
    Runtime,
    Literal {
        value: String,
    },
    Server {
        index: u32,
        servers: Vec<ServerEntry>,
    },
}

/// Builds one client operation plan per normalized IR operation.
#[must_use]
pub fn build_client_model(
    analyzed: &Analyzed,
    config: &ResolvedConfig,
    sink: &mut DiagnosticSink,
) -> ClientModel {
    // The pipeline calls this only when the resolved client artifact is enabled, which also
    // requires the config resolver to materialize client settings.
    let client = config
        .client
        .as_ref()
        .expect("the client model runs only when the client artifact is enabled");
    let projector = PrimitiveDomainProjector::new(&analyzed.ir);
    let deep_object = config.compat.deep_object_encoding;
    let oas_version = analyzed.ir.version;
    diagnose_security_schemes(&analyzed.ir, sink);
    // The config layer already answered the pure-config half of the unchecked-data policy, before
    // any document was read. This is the half only the document can answer.
    let unchecked = config
        .validation
        .as_ref()
        .map_or(UncheckedPolicy::Warn, |validation| validation.unchecked);
    for operation in &analyzed.ir.operations {
        diagnose_operation_response_media(operation, &projector, sink);
        if unchecked != UncheckedPolicy::Allow {
            diagnose_unchecked_raw_streams(
                operation,
                &projector,
                unchecked == UncheckedPolicy::Error,
                sink,
            );
        }
    }
    let security_schemes = index_security_schemes(&analyzed.ir);
    let operations: Vec<_> = analyzed
        .ir
        .operations
        .iter()
        .enumerate()
        .map(|(operation_index, operation)| {
            let effective_security = operation
                .security
                .as_ref()
                .unwrap_or(&analyzed.ir.root_security)
                .clone();
            let effective_servers = if operation.servers.is_empty() {
                analyzed.ir.root_servers.clone()
            } else {
                operation.servers.clone()
            };
            let base_url = match &client.base_url {
                ResolvedBaseUrl::Runtime => BaseUrlPlan::Runtime,
                ResolvedBaseUrl::Literal { value } => BaseUrlPlan::Literal {
                    value: value.clone(),
                },
                ResolvedBaseUrl::Server { index } => BaseUrlPlan::Server {
                    index: *index,
                    servers: effective_servers,
                },
            };
            let param_plans =
                plan_parameters(operation, &projector, deep_object, oas_version, sink);
            let querystring_plan = operation
                .querystring
                .as_ref()
                .map(|querystring| plan_querystring(querystring, &projector, deep_object, sink));
            diagnose_security(operation, &effective_security, &analyzed.ir, sink);
            diagnose_cookie_object_security(
                &param_plans,
                &effective_security,
                &analyzed.ir,
                &projector,
                sink,
            );
            diagnose_cookie_object_parameters(operation, &param_plans, &projector, sink);
            if let Some(querystring) = &querystring_plan {
                diagnose_querystring_security(querystring, &effective_security, &analyzed.ir, sink);
            }
            let auth_plan = plan_auth(
                operation,
                &effective_security,
                &security_schemes,
                oas_version,
                sink,
            );
            let credential_cookies = if param_plans
                .iter()
                .any(|plan| plan.resolved.helper == HelperId::CookieStyle)
            {
                reachable_api_key_names(&effective_security, &analyzed.ir, ParamLocation::Cookie)
                    .into_iter()
                    .map(str::to_owned)
                    .collect()
            } else {
                Vec::new()
            };
            diagnose_base_url(operation, &base_url, sink);
            let body_plan = operation
                .request_body
                .as_ref()
                .and_then(|body| build_body_plan(&body.media_types, &projector));
            if let Some(body) = &operation.request_body {
                diagnose_request_media(&body.media_types, &projector, sink);
                for media in &body.media_types {
                    let checks = body_plan
                        .as_ref()
                        .map_or(MemberChecks::Called, |plan| plan.member_checks(&media.full));
                    let plan = body_plan
                        .as_ref()
                        .and_then(|plan| plan.plan_for(&media.full));
                    diagnose_form_media(media, plan, &projector, deep_object, checks, sink);
                    diagnose_positional_media(media, plan, checks, &projector, sink);
                }
            }
            for response in &operation.responses {
                for media in &response.media_types {
                    diagnose_positional_response_media(media, &projector, sink);
                    diagnose_array_form_data_response(media, &projector, sink);
                }
            }
            let response_table = response_table(operation, oas_version, &projector, sink);
            // Each entry is accepted under the key the runtime selects it by, so a multipart stream asks for its media without the boundary the server chooses.
            let accept = build_accept(response_table.iter().flat_map(|response| {
                response
                    .media
                    .iter()
                    .map(|media| (media.content_type.as_str(), media.range_kind))
            }));
            OperationPlan {
                operation_index,
                param_plans,
                querystring_plan,
                body_plan,
                response_table,
                accept,
                base_url,
                credential_headers: credential_headers(&effective_security, &analyzed.ir),
                credential_cookies,
                auth_plan,
            }
        })
        .collect();
    let base_url_required = operations
        .iter()
        .any(|operation| has_relative_server_url(&operation.base_url));
    ClientModel {
        operations,
        base_url_required,
    }
}

fn diagnose_security_schemes(ir: &Ir, sink: &mut DiagnosticSink) {
    for scheme in &ir.security_schemes {
        match &scheme.kind {
            SecKind::OAuth2 { flows, .. } => {
                if flows.is_empty() {
                    sink.push(source_diagnostic(
                        CODE_OAUTH2_EMPTY_FLOWS,
                        if flows.declared {
                            "oauth2 scheme declares no flows"
                        } else {
                            "oauth2 scheme requires flows"
                        },
                        &scheme.source,
                        if flows.declared {
                            Severity::Warning
                        } else {
                            Severity::Error
                        },
                    ));
                }
                diagnose_oauth_flow(
                    scheme,
                    "implicit",
                    flows.implicit.as_ref(),
                    &["authorizationUrl"],
                    sink,
                );
                diagnose_oauth_flow(
                    scheme,
                    "password",
                    flows.password.as_ref(),
                    &["tokenUrl"],
                    sink,
                );
                diagnose_oauth_flow(
                    scheme,
                    "clientCredentials",
                    flows.client_credentials.as_ref(),
                    &["tokenUrl"],
                    sink,
                );
                diagnose_oauth_flow(
                    scheme,
                    "authorizationCode",
                    flows.authorization_code.as_ref(),
                    &["authorizationUrl", "tokenUrl"],
                    sink,
                );
                diagnose_oauth_flow(
                    scheme,
                    "deviceAuthorization",
                    flows.device_authorization.as_ref(),
                    &["deviceAuthorizationUrl", "tokenUrl"],
                    sink,
                );
            }
            SecKind::OpenIdConnect { url } => {
                if url.is_empty() {
                    sink.push(source_diagnostic(
                        CODE_OPENID_CONNECT_URL,
                        "openIdConnect scheme requires openIdConnectUrl",
                        &scheme.source,
                        Severity::Error,
                    ));
                } else if !is_uri_reference(url) {
                    sink.push(source_diagnostic(
                        CODE_OPENID_CONNECT_URL,
                        format!("openIdConnectUrl '{url}' is not an RFC 3986 URI-reference"),
                        &scheme.source,
                        Severity::Error,
                    ));
                }
            }
            SecKind::Http { scheme: token, .. } => {
                // The scheme is emitted verbatim into `Authorization: <scheme> <credentials>`. An
                // absent/empty scheme (unwrap_or_default at parse) produces `Authorization:
                // <credentials>` and a non-token scheme (spaces, commas) lets the header re-parse
                // split fields, so fail loudly rather than emit a malformed request.
                if token.is_empty() {
                    sink.push(source_diagnostic(
                        CODE_HTTP_SCHEME_TOKEN,
                        format!(
                            "http security scheme '{}' must declare a scheme token",
                            scheme.name
                        ),
                        &scheme.source,
                        Severity::Error,
                    ));
                } else if !token.bytes().all(crate::media::is_tchar) {
                    sink.push(source_diagnostic(
                        CODE_HTTP_SCHEME_TOKEN,
                        format!(
                            "http security scheme '{}' scheme '{token}' is not an RFC 9110 token",
                            scheme.name
                        ),
                        &scheme.source,
                        Severity::Error,
                    ));
                }
            }
            _ => {}
        }
    }
}

fn diagnose_oauth_flow(
    scheme: &NamedSecurityScheme,
    key: &str,
    flow: Option<&OAuthFlow>,
    required_fields: &[&str],
    sink: &mut DiagnosticSink,
) {
    let Some(flow) = flow else {
        return;
    };
    let source = oauth_flow_source(scheme, key);
    // `refreshUrl` is never a required flow URL, so it carries a literal `false`; the others ask the caller's list.
    // Both the missing-required and malformed-reference checks run per field — a field is never both (a missing URL cannot be malformed) so a single pass over one table emits the same diagnostics the two separate passes did.
    for (field, required, value) in [
        (
            "authorizationUrl",
            required_fields.contains(&"authorizationUrl"),
            flow.authorization_url.as_deref(),
        ),
        (
            "deviceAuthorizationUrl",
            required_fields.contains(&"deviceAuthorizationUrl"),
            flow.device_authorization_url.as_deref(),
        ),
        (
            "tokenUrl",
            required_fields.contains(&"tokenUrl"),
            flow.token_url.as_deref(),
        ),
        ("refreshUrl", false, flow.refresh_url.as_deref()),
    ] {
        if required && value.is_none() {
            sink.push(source_diagnostic(
                CODE_OAUTH2_FLOW_REQUIRED_URL,
                format!("{key} flow requires {field}"),
                &source,
                Severity::Error,
            ));
        }
        if let Some(value) = value.filter(|value| !is_uri_reference(value)) {
            sink.push(source_diagnostic(
                CODE_OAUTH2_FLOW_URL,
                format!("{key} {field} '{value}' is not an RFC 3986 URI-reference"),
                &source,
                Severity::Error,
            ));
        }
    }
}

fn oauth_flow_source(scheme: &NamedSecurityScheme, key: &str) -> SourceRef {
    let flows_pointer = append_pointer(&scheme.source.json_pointer, "flows");
    SourceRef {
        json_pointer: append_pointer(&flows_pointer, key),
        ..scheme.source.clone()
    }
}

fn is_uri_reference(value: &str) -> bool {
    // OAS 3.0.4 §4.6 and 3.1.1 §4.7 permit every URL field to be an RFC 3986
    // relative reference unless that field says otherwise; OAuth flow URLs and
    // `openIdConnectUrl` do not. Do not restore an absolute-URI check based on an
    // OAS 3.1 JSON Schema revision's `format: uri`: that schema is non-normative,
    // and the specification makes its prose authoritative when they differ.
    fluent_uri::UriRef::parse(value).is_ok()
}

fn is_absolute_url(value: &str) -> bool {
    url::Url::parse(value).is_ok_and(|url| !url.cannot_be_a_base())
}

pub(crate) fn parameter_plan(
    parameter: &crate::ir::Param,
    projector: &PrimitiveDomainProjector<'_>,
    deep_object: DeepObjectEncoding,
    version: OasVersion,
) -> ParameterPlan {
    let projection = projector.project(&parameter.schema);
    let schema_is_object_only = matches!(
        projection,
        Projection::Known(domain)
            if domain_is_required_with_optional_null(domain, Domain::OBJECT)
    );
    let schema_is_string_only = matches!(
        projection,
        Projection::Known(domain)
            if domain_is_required_with_optional_null(domain, Domain::STRING)
    );
    ParameterPlan {
        name: parameter.name.clone(),
        schema: parameter.schema.clone(),
        resolved: resolve_parameter_serialization(
            parameter,
            schema_is_object_only,
            schema_is_string_only,
            projector.may_admit_collection(&parameter.schema),
            deep_object,
            version,
        ),
        caller_serialized: parameter_requires_caller_serialization(
            parameter,
            schema_is_string_only,
        ),
        source: parameter.source.clone(),
    }
}

/// Which serialization a querystring's content media type selects, without the planned fields.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum QuerystringMediaClass {
    FormUrlencoded,
    Json,
    Text,
    CallerSerialized,
}

/// The one decision every artifact reads about a querystring's media type. The client plans its encoding from it, and the types, validators and zod artifacts read it to type a caller-serialized value as the caller's `string` rather than as its schema.
pub(crate) fn classify_querystring_media(
    media: &MediaType,
    projector: &PrimitiveDomainProjector<'_>,
) -> QuerystringMediaClass {
    if media.essence == "application/x-www-form-urlencoded" {
        QuerystringMediaClass::FormUrlencoded
    } else if is_json(&media.essence) {
        QuerystringMediaClass::Json
    } else if media.essence == "text/plain"
        && matches!(
            projector.project(&media.schema),
            Projection::Known(domain)
                if domain_is_required_with_optional_null(domain, Domain::STRING)
        )
    {
        QuerystringMediaClass::Text
    } else {
        QuerystringMediaClass::CallerSerialized
    }
}

/// Whether a querystring's value is typed as its schema without `null`: a text querystring whose schema also admits null. A query string is text and cannot carry a JSON null, so the value every artifact types is the string part of the schema.
pub(crate) fn querystring_excludes_null(
    media: &MediaType,
    projector: &PrimitiveDomainProjector<'_>,
) -> bool {
    classify_querystring_media(media, projector) == QuerystringMediaClass::Text
        && matches!(
            projector.project(&media.schema),
            Projection::Known(domain) if domain.contains(Domain::NULL)
        )
}

fn plan_querystring(
    querystring: &QuerystringParam,
    projector: &PrimitiveDomainProjector<'_>,
    deep_object: DeepObjectEncoding,
    sink: &mut DiagnosticSink,
) -> QuerystringPlan {
    let media = &querystring.media;
    let encoding = match classify_querystring_media(media, projector) {
        QuerystringMediaClass::FormUrlencoded => {
            diagnose_form_media(
                media,
                None,
                projector,
                deep_object,
                MemberChecks::Called,
                sink,
            );
            QuerystringEncoding::FormUrlencoded {
                fields: form_fields(media, FieldFraming::Urlencoded, projector),
            }
        }
        QuerystringMediaClass::Json => QuerystringEncoding::Json,
        QuerystringMediaClass::Text => QuerystringEncoding::Text,
        QuerystringMediaClass::CallerSerialized => {
            sink.push(source_diagnostic(
            CODE_CONTENT_CALLER_SERIALIZED,
            format!(
                "querystring parameter '{}' media type '{}' is caller-serialized; input is the pre-serialized string",
                querystring.name, media.full
            ),
            &querystring.source,
            Severity::Warning,
        ));
            QuerystringEncoding::CallerSerialized
        }
    };
    QuerystringPlan {
        name: querystring.name.clone(),
        required: querystring.required,
        schema: media.schema.clone(),
        encoding,
        source: querystring.source.clone(),
    }
}

pub(crate) fn build_body_plan(
    media_types: &[MediaType],
    projector: &PrimitiveDomainProjector<'_>,
) -> Option<BodyPlan> {
    if media_types.is_empty() {
        return None;
    }
    let discriminated =
        media_types.len() > 1 || media_types[0].range_kind != MediaRangeKind::Concrete;
    if discriminated {
        // Arms discriminate on the canonical full media type, so two parameter-differing keys
        // (e.g. two parameterized JSON media types) stay distinct arms. Ordering is BTreeMap-stable
        // by canonical-full-type byte order, independent of source declaration order.
        let mut arms = media_types
            .iter()
            .map(|media| BodyPlanArm {
                media: media.full.clone(),
                plan: body_plan_for_media(media, projector),
                source: media.source.clone(),
            })
            .collect::<Vec<_>>();
        arms.sort_by(|left, right| left.media.cmp(&right.media));
        return Some(BodyPlan::ContentTypeDiscriminated {
            arms,
            all_concrete: media_types
                .iter()
                .all(|media| media.range_kind == MediaRangeKind::Concrete),
        });
    }
    Some(body_plan_for_media(&media_types[0], projector))
}

/// Classifies a request body media type by its essence (`media.essence`) — the wire serialization
/// (JSON, urlencoded, multipart, text, binary) is an essence-level decision, so a parameterized JSON
/// key still serializes as JSON — while the emitted `contentType` string is the canonical full media
/// type (`media.full`), preserving any parameters onto the wire.
pub(crate) fn body_plan_for_media(
    media: &MediaType,
    projector: &PrimitiveDomainProjector<'_>,
) -> BodyPlan {
    let schema = media.schema_present.then(|| media.schema.clone());
    // Streaming is decided before every other essence rule, exactly as it is on the response side:
    // a marked `+json` or `text/*` body must never be silently buffered by the rule that would
    // otherwise claim it. A media class the compiler already refuses never reaches here — the
    // request diagnostics run that refusal first.
    if let Some(stream) = media_stream_kind(media) {
        let items = |kind| StreamItems {
            kind,
            schema: media.schema.clone(),
        };
        match stream {
            StreamKind::Sse | StreamKind::Raw => BodyPlan::TopLevelStream {
                media: media.full.clone(),
                items: None,
                source: media.source.clone(),
            },
            StreamKind::Sequence(kind @ (SequenceKind::SseJson | SequenceKind::SseText { .. })) => {
                BodyPlan::TopLevelStream {
                    media: media.full.clone(),
                    items: Some(items(kind)),
                    source: media.source.clone(),
                }
            }
            StreamKind::Sequence(kind @ (SequenceKind::JsonLines | SequenceKind::JsonSeq)) => {
                BodyPlan::Sequence {
                    media: media.full.clone(),
                    items: items(kind),
                    source: media.source.clone(),
                }
            }
            StreamKind::Sequence(SequenceKind::Multipart) => {
                match stream_slot(media)
                    .and_then(|slot| positional_request_part(media, &slot, projector))
                {
                    Some(part) => BodyPlan::MultipartSequence {
                        media: media.full.clone(),
                        limit: stream_request_part_limit(&part, projector),
                        part: Box::new(part),
                        source: media.source.clone(),
                    },
                    // A form-data item that names no part is refused (OASTS5106), so nothing is generated from this plan; it stays the caller's bytes only so planning stays total.
                    None => BodyPlan::TopLevelBinary {
                        media: media.full.clone(),
                        schema,
                        source: media.source.clone(),
                    },
                }
            }
        }
    } else if is_json(&media.essence) {
        BodyPlan::Json {
            media: media.full.clone(),
            schema,
            source: media.source.clone(),
        }
    } else if media.essence == "application/x-www-form-urlencoded" {
        BodyPlan::FormUrlencoded {
            media: media.full.clone(),
            fields: form_fields(media, FieldFraming::Urlencoded, projector),
            source: media.source.clone(),
        }
    } else if let Some(parts) = positional_parts_plan(media, projector) {
        BodyPlan::PositionalMultipart {
            media: media.full.clone(),
            parts: Box::new(parts),
            source: media.source.clone(),
        }
    } else if media.essence == "multipart/form-data" {
        BodyPlan::Multipart {
            media: media.full.clone(),
            fields: form_fields(media, FieldFraming::ByName, projector),
            source: media.source.clone(),
        }
    } else if media.essence.starts_with("text/") {
        BodyPlan::TopLevelText {
            media: media.full.clone(),
            schema,
            source: media.source.clone(),
        }
    } else {
        BodyPlan::TopLevelBinary {
            media: media.full.clone(),
            schema,
            source: media.source.clone(),
        }
    }
}

pub(crate) fn form_fields(
    media: &MediaType,
    framing: FieldFraming,
    projector: &PrimitiveDomainProjector<'_>,
) -> Vec<FormFieldPlan> {
    let Ok(properties) = collect_form_properties(&media.schema, projector) else {
        return Vec::new();
    };
    properties
        .into_iter()
        .map(|property| {
            let encoding = media
                .encodings
                .iter()
                .find(|(field, _)| field == property.name)
                .map(|(_, encoding)| encoding);
            field_plan(
                &property,
                encoding,
                media,
                framing,
                PartPosition::ByName,
                projector,
            )
        })
        .collect()
}

/// The shape of a multipart body schema, which decides whether the body is encoded by position (OAS 3.2 §4.14.5.2).
enum PositionalShape<'a> {
    /// An array schema: its `prefixItems` and what may follow them.
    Slots {
        prefix: &'a [SchemaNode],
        rest: PositionalRest<'a>,
    },
    /// No schema, or one that constrains nothing.
    Unconstrained,
    /// A constrained schema that is not an array schema.
    NotArray,
    /// A composition that admits an array, which is not resolved into slots.
    Composed,
}

/// What may follow the `prefixItems` of a positional body.
enum PositionalRest<'a> {
    Schema(&'a SchemaNode),
    /// `items` absent or `true`: later items are admitted and constrained by nothing.
    Allowed,
    /// `items: false`: no item may follow the prefix.
    Forbidden,
}

fn positional_shape<'a>(
    schema: &'a SchemaNode,
    projector: &'a PrimitiveDomainProjector<'_>,
) -> PositionalShape<'a> {
    let resolved = projector.resolve_schema(schema).unwrap_or(schema);
    match resolved {
        SchemaNode::Array { items, .. } => PositionalShape::Slots {
            prefix: &[],
            rest: positional_rest(items, projector),
        },
        SchemaNode::Tuple {
            prefix_items, rest, ..
        } => PositionalShape::Slots {
            prefix: prefix_items,
            rest: match rest {
                TupleRest::Allowed => PositionalRest::Allowed,
                TupleRest::Forbidden => PositionalRest::Forbidden,
                TupleRest::Schema(items) => positional_rest(items, projector),
            },
        },
        SchemaNode::Any { .. } => PositionalShape::Unconstrained,
        SchemaNode::AllOf { .. } | SchemaNode::OneOf { .. } | SchemaNode::AnyOf { .. } if matches!(projector.project(resolved), Projection::Known(domain) if domain.contains(Domain::ARRAY)) => {
            PositionalShape::Composed
        }
        SchemaNode::Ref { .. }
        | SchemaNode::Primitive { .. }
        | SchemaNode::Finite { .. }
        | SchemaNode::Object { .. }
        | SchemaNode::AllOf { .. }
        | SchemaNode::OneOf { .. }
        | SchemaNode::AnyOf { .. }
        | SchemaNode::Never { .. }
        | SchemaNode::Unknown { .. } => PositionalShape::NotArray,
    }
}

fn positional_rest<'a>(
    items: &'a SchemaNode,
    projector: &'a PrimitiveDomainProjector<'_>,
) -> PositionalRest<'a> {
    if matches!(
        projector.resolve_schema(items).unwrap_or(items),
        SchemaNode::Never { .. }
    ) {
        PositionalRest::Forbidden
    } else {
        PositionalRest::Schema(items)
    }
}

/// One slot of a body encoded by position: the schema of its item, its Encoding Object and whether the caller must supply it.
struct PositionalSlot<'a> {
    schema: Cow<'a, SchemaNode>,
    encoding: Option<&'a EncodingObject>,
    required: bool,
    /// Whether the slot takes the schema of the items after `prefixItems`, as a `prefixEncoding` entry past them and the rest slot do.
    from_rest: bool,
}

struct PositionalSlots<'a> {
    prefix: Vec<PositionalSlot<'a>>,
    rest: Option<PositionalSlot<'a>>,
}

impl<'a> PositionalSlots<'a> {
    /// Every slot with its position, the rest slot at the first position past the prefix.
    fn indexed(&self) -> impl Iterator<Item = (usize, &PositionalSlot<'a>)> {
        self.prefix.iter().chain(&self.rest).enumerate()
    }
}

/// Which side of an exchange a multipart media type ordered by position is on: a request body the client encodes, or a response it decodes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PositionalDirection {
    Request,
    Response,
}

/// Why a multipart media type is not ordered by position.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum NotPositional {
    Range,
    Streamed,
    FormDataUnconstrained,
    Unconstrained,
    NotArray,
    Composed,
}

impl NotPositional {
    fn reason(self, direction: PositionalDirection) -> &'static str {
        match direction {
            PositionalDirection::Request => match self {
                Self::Range => {
                    "the media type is a range, so the body is sent as the caller's raw bytes, not encoded by position"
                }
                Self::Streamed => {
                    "the body is marked x-oasts-streaming, so it is sent as the caller's byte stream, not encoded by position"
                }
                Self::FormDataUnconstrained => {
                    "the body has no array schema, so it is encoded by name, not by position"
                }
                Self::Unconstrained => {
                    "the body has no array schema, so it is sent as the caller's raw bytes"
                }
                Self::NotArray => {
                    "the body schema is not an array schema, so the body is not encoded by position"
                }
                Self::Composed => {
                    "the body schema is an array only through allOf, oneOf or anyOf, which encoding by position does not resolve"
                }
            },
            PositionalDirection::Response => match self {
                Self::Range => {
                    "the media type is a range, so the response is not decoded by position"
                }
                Self::Streamed => {
                    "the response is marked x-oasts-streaming, so it is read as a byte stream, not decoded by position"
                }
                Self::FormDataUnconstrained | Self::Unconstrained => {
                    "the response has no array schema, so it is decoded by name, not by position"
                }
                Self::NotArray => {
                    "the response schema is not an array schema, so the response is not decoded by position"
                }
                Self::Composed => {
                    "the response schema is an array only through allOf, oneOf or anyOf, which decoding by position does not resolve"
                }
            },
        }
    }
}

/// The slots of a multipart media type ordered by position, or why it is not: the one decision the body plan, the response plan, their diagnostics and the boundary warning all take.
/// Only an OpenAPI 3.2 multipart media type that is one concrete media type with no `itemSchema` (which makes it a stream of parts instead) and an array schema is ordered by position; `multipart/form-data` then is array-modelled (§4.14.5.3).
/// A request body must also be sent buffered; a response marked `x-oasts-streaming` is classified first and then read as a byte stream, so the mark is not decided here.
/// A response other than `multipart/form-data` with no schema, or an unconstrained one, is ordered by position too, as items constrained by nothing (§4.14.5.2).
/// Slot `i` takes `prefixItems[i]`, or past them the rest schema, and `prefixEncoding[i]`, or past it `itemEncoding` (§4.14.5.2); `prefixEncoding` entries past `prefixItems` add optional slots when later items are admitted.
/// An unconstrained rest (`items` absent or `true`) is a slot of a request body only when `itemEncoding` describes it, and always a slot of a response, whose later parts are decoded by their own Content-Type.
/// The reasons are tried in order, so the first that applies is the one reported; `None` is a media type that is not an OpenAPI 3.2 multipart media type at all, which never carries positional Encoding Objects either.
fn positional_decision<'a>(
    media: &'a MediaType,
    projector: &'a PrimitiveDomainProjector<'_>,
    direction: PositionalDirection,
) -> Option<Result<PositionalSlots<'a>, NotPositional>> {
    (media.oas_version >= OasVersion::V3_2
        && media.essence.starts_with("multipart/")
        && media.sequence.is_none())
    .then(|| positional_slots_of(media, projector, direction, false))
}

/// The single slot of an OpenAPI 3.2 multipart stream (`itemSchema`, §4.14.3.1.1), or `None` for any other media type: every part takes the item schema and `itemEncoding`, as the rest slot of a body ordered by position takes its rest schema, so the slot is built and diagnosed by the rest slot's rules.
/// Borrowed and marked `from_rest`, so an unconstrained item of `multipart/form-data` is a caller-named slot, as an unconstrained rest is.
fn stream_slot(media: &MediaType) -> Option<PositionalSlot<'_>> {
    matches!(media.sequence, Some(Sequence::Multipart)).then(|| PositionalSlot {
        schema: Cow::Borrowed(&media.schema),
        encoding: media.item_encoding.as_deref(),
        required: false,
        from_rest: true,
    })
}

/// The part an MSW handler frames each item of an OpenAPI 3.2 multipart stream response as, planned as a streamed request's part is, since the handler is the side that sends it; `None` for a media type that is no such stream, or for a form-data stream whose item names no part (OASTS5202).
pub(crate) fn handler_stream_part(
    media: &MediaType,
    projector: &PrimitiveDomainProjector<'_>,
) -> Option<PositionalPartPlan> {
    stream_slot(media).and_then(|slot| positional_request_part(media, &slot, projector))
}

/// The label a diagnostic about the part of a multipart stream names it by, where a part decoded by position is named by its index.
const STREAM_PART_LABEL: &str = "streamed by itemSchema";

/// `nested` says the media type is that of a nested multipart part (§4.15.2), whose parts are ordered by position even with no array schema, constrained by nothing, as a response's are: it has no raw bytes of its own to send instead.
fn positional_slots_of<'a>(
    media: &'a MediaType,
    projector: &'a PrimitiveDomainProjector<'_>,
    direction: PositionalDirection,
    nested: bool,
) -> Result<PositionalSlots<'a>, NotPositional> {
    if media.range_kind != MediaRangeKind::Concrete {
        return Err(NotPositional::Range);
    }
    let request = direction == PositionalDirection::Request;
    if request && media_stream_kind(media).is_some() {
        return Err(NotPositional::Streamed);
    }
    let form_data = media.essence == "multipart/form-data";
    let (prefix, rest) = match positional_shape(&media.schema, projector) {
        PositionalShape::Slots { prefix, rest } => (prefix, rest),
        PositionalShape::Unconstrained if form_data => {
            return Err(NotPositional::FormDataUnconstrained);
        }
        PositionalShape::Unconstrained if request && !nested => {
            return Err(NotPositional::Unconstrained);
        }
        PositionalShape::Unconstrained => (&[][..], PositionalRest::Allowed),
        PositionalShape::NotArray => return Err(NotPositional::NotArray),
        PositionalShape::Composed => return Err(NotPositional::Composed),
    };
    let item_encoding = media.item_encoding.as_deref();
    let (rest_schema, opens_rest) = match rest {
        PositionalRest::Schema(schema) => (Some(Cow::Borrowed(schema)), true),
        PositionalRest::Allowed => (
            Some(Cow::Owned(SchemaNode::Any {
                meta: SchemaMeta {
                    source: media.source.clone(),
                    ..SchemaMeta::default()
                },
            })),
            !request || item_encoding.is_some(),
        ),
        PositionalRest::Forbidden => (None, false),
    };
    let extension = media.prefix_encodings.len().saturating_sub(prefix.len());
    let prefix_slots = prefix
        .iter()
        .map(|schema| (Cow::Borrowed(schema), false))
        .chain(
            rest_schema
                .iter()
                .flat_map(|schema| std::iter::repeat_n((schema.clone(), true), extension)),
        )
        .enumerate()
        .map(|(index, (schema, from_rest))| PositionalSlot {
            schema,
            encoding: media.prefix_encodings.get(index).or(item_encoding),
            required: index < prefix.len(),
            from_rest,
        })
        .collect();
    Ok(PositionalSlots {
        prefix: prefix_slots,
        rest: rest_schema
            .filter(|_| opens_rest)
            .map(|schema| PositionalSlot {
                schema,
                encoding: item_encoding,
                required: false,
                from_rest: true,
            }),
    })
}

/// The slots of a request body encoded by position, or `None` when the body is not.
fn positional_slots<'a>(
    media: &'a MediaType,
    projector: &'a PrimitiveDomainProjector<'_>,
) -> Option<PositionalSlots<'a>> {
    positional_decision(media, projector, PositionalDirection::Request)?.ok()
}

/// Whether a request body media type is planned as a body encoded by position, array-modelled `multipart/form-data` included, so no by-name property correlation applies to it.
pub(crate) fn encodes_by_position(
    media: &MediaType,
    projector: &PrimitiveDomainProjector<'_>,
) -> bool {
    positional_parts_plan(media, projector).is_some()
}

/// How a slot of array-modelled `multipart/form-data` names its part, and the schema of the value the part carries.
struct FormDataSlot<'a> {
    naming: FormDataSlotNaming<'a>,
    value: Cow<'a, SchemaNode>,
}

enum FormDataSlotNaming<'a> {
    Named(&'a str),
    Caller,
}

/// The part a slot of array-modelled `multipart/form-data` describes (§4.14.5.2, §4.14.5.3), or `None` when its item schema names no part in a way oasts can send.
/// An object with exactly one property names the part after it, and the part carries the property's value; a caller-named slot is the rest when it constrains nothing (`items: {}`, or `items` absent or `true` where `itemEncoding` opens it), or an object with no properties, an `additionalProperties` schema and `maxProperties: 1`, the generic name/value pair, whose value the `additionalProperties` schema describes.
fn form_data_slot<'a>(
    slot: &PositionalSlot<'a>,
    projector: &'a PrimitiveDomainProjector<'_>,
) -> Option<FormDataSlot<'a>> {
    let borrowed = match &slot.schema {
        Cow::Borrowed(schema) => *schema,
        // Only an unconstrained rest is built here rather than borrowed from the document.
        Cow::Owned(schema) => {
            return Some(FormDataSlot {
                naming: FormDataSlotNaming::Caller,
                value: Cow::Owned(schema.clone()),
            });
        }
    };
    match projector.resolve_schema(borrowed).unwrap_or(borrowed) {
        SchemaNode::Object { properties, .. } if properties.len() == 1 => {
            let (name, value, _) = &properties[0];
            Some(FormDataSlot {
                naming: FormDataSlotNaming::Named(name),
                value: Cow::Borrowed(value),
            })
        }
        SchemaNode::Object {
            properties,
            additional_properties: AdditionalProperties::Schema(value),
            meta,
            ..
        } if properties.is_empty() && meta.object_constraints().max_properties == Some(1) => {
            Some(FormDataSlot {
                naming: FormDataSlotNaming::Caller,
                value: Cow::Borrowed(value),
            })
        }
        SchemaNode::Any { .. } if slot.from_rest => Some(FormDataSlot {
            naming: FormDataSlotNaming::Caller,
            value: Cow::Borrowed(borrowed),
        }),
        _ => None,
    }
}

/// The Encoding Object a slot of array-modelled `multipart/form-data` is planned with, and the source of the Encoding Object whose RFC 6570 fields were dropped, if they were.
/// RFC 6570 fields apply to form data (§4.15.1.2), but a styled array or object would be one text part, which a part by position cannot carry: such a value ignores them, and its `contentType`, which they make ignored, so it is sent by the default table, as JSON.
fn form_data_slot_encoding<'a>(
    encoding: Option<&'a EncodingObject>,
    value: &SchemaNode,
    version: OasVersion,
    projector: &PrimitiveDomainProjector<'_>,
) -> (Option<Cow<'a, EncodingObject>>, Option<&'a SourceRef>) {
    let Some(encoding) = encoding else {
        return (None, None);
    };
    if encoding.has_rfc6570_fields()
        && default_part_media(
            value,
            version,
            PartPosition::ByPosition,
            projector,
            &mut HashSet::new(),
        )
        .0 == JSON_PART_MEDIA
    {
        let mut unstyled = encoding.clone();
        unstyled.style = None;
        unstyled.explode = None;
        unstyled.allow_reserved = false;
        unstyled.allow_reserved_explicit = false;
        unstyled.content_type = None;
        (Some(Cow::Owned(unstyled)), Some(&encoding.source))
    } else {
        (Some(Cow::Borrowed(encoding)), None)
    }
}

/// The parts of a request body encoded by position, or `None` when it is not, or when it is array-modelled `multipart/form-data` with an item schema that names no part (OASTS5106).
fn positional_parts_plan(
    media: &MediaType,
    projector: &PrimitiveDomainProjector<'_>,
) -> Option<PositionalPartsPlan> {
    positional_parts_from(media, &positional_slots(media, projector)?, projector)
}

/// The part one slot of a request body encoded by position sends, the rest slot and a stream's one slot included, or `None` for a slot of array-modelled `multipart/form-data` whose item schema names no part (OASTS5106).
fn positional_request_part(
    media: &MediaType,
    slot: &PositionalSlot<'_>,
    projector: &PrimitiveDomainProjector<'_>,
) -> Option<PositionalPartPlan> {
    let form_data = media.essence == "multipart/form-data";
    if !form_data {
        let property = FormProperty {
            name: "",
            schema: slot.schema.clone(),
            required: slot.required,
        };
        let mut value = field_plan(
            &property,
            slot.encoding,
            media,
            FieldFraming::PerMedia,
            PartPosition::ByPosition,
            projector,
        );
        // An unnamed part has no Content-Disposition to carry a filename in.
        value.wrapper.filename = false;
        return Some(PositionalPartPlan {
            naming: PartNaming::Unnamed,
            value,
            headers: part_headers(slot.encoding, projector).sent,
        });
    }
    let named = form_data_slot(slot, projector)?;
    let (encoding, _) =
        form_data_slot_encoding(slot.encoding, &named.value, media.oas_version, projector);
    let (name, naming) = match named.naming {
        FormDataSlotNaming::Named(name) => (name, PartNaming::Named(name.to_owned())),
        FormDataSlotNaming::Caller => ("", PartNaming::Caller),
    };
    let property = FormProperty {
        name,
        schema: named.value,
        required: slot.required,
    };
    Some(PositionalPartPlan {
        naming,
        value: field_plan(
            &property,
            encoding.as_deref(),
            media,
            FieldFraming::PerMedia,
            PartPosition::ByPosition,
            projector,
        ),
        headers: Vec::new(),
    })
}

fn positional_parts_from(
    media: &MediaType,
    slots: &PositionalSlots<'_>,
    projector: &PrimitiveDomainProjector<'_>,
) -> Option<PositionalPartsPlan> {
    let part = |slot: &PositionalSlot<'_>| positional_request_part(media, slot, projector);
    let required = slots.prefix.iter().filter(|slot| slot.required).count();
    let prefix: Vec<PositionalPartPlan> = slots.prefix.iter().map(part).collect::<Option<_>>()?;
    let rest = match &slots.rest {
        Some(slot) => Some(part(slot)?),
        None => None,
    };
    // An upload is never checked against a schema, and a nested part's value carries uploads of its own, so where a part can carry either, the parts are counted but not compared.
    let compares_values = prefix
        .iter()
        .chain(&rest)
        .all(|part| !part.value.admits_upload() && part.value.nested.is_none());
    let (min_parts, checks) = positional_array_checks(media, compares_values, projector);
    Some(PositionalPartsPlan {
        prefix,
        rest,
        required,
        min_parts,
        checks,
    })
}

/// The `minItems` of a body encoded by position and its array keywords as an array schema over the values of its parts (`PositionalPartsPlan::checks`): `minItems`, `maxItems` and `uniqueItems` (OAS 3.2 §4.14.5.2 sends one part per item, so they count and compare parts), and `contains` with its bounds.
/// `uniqueItems` and `contains` compare part values, so they are left out unless `compares_values` says no part can carry an upload, which is binary data no schema keyword evaluates (OAS 3.2 §4.24.4.3.1).
fn positional_array_checks(
    media: &MediaType,
    compares_values: bool,
    projector: &PrimitiveDomainProjector<'_>,
) -> (usize, Option<SchemaNode>) {
    let meta = projector
        .resolve_schema(&media.schema)
        .unwrap_or(&media.schema)
        .meta();
    let constraints = meta
        .array_constraints
        .as_deref()
        .map(|constraints| ArrayConstraints {
            unique_items: constraints.unique_items && compares_values,
            ..constraints.clone()
        })
        .filter(|constraints| {
            constraints.min_items.is_some()
                || constraints.max_items.is_some()
                || constraints.unique_items
        });
    let contains = meta
        .validation_applicators
        .as_deref()
        .and_then(|applicators| applicators.contains.clone())
        .filter(|_| compares_values);
    let min_parts = constraints
        .as_ref()
        .and_then(|constraints| constraints.min_items)
        .map_or(0, |min| usize::try_from(min).unwrap_or(usize::MAX));
    if constraints.is_none() && contains.is_none() {
        return (min_parts, None);
    }
    let source = meta.source.clone();
    let checks = SchemaNode::Array {
        items: Box::new(SchemaNode::Any {
            meta: SchemaMeta {
                source: source.clone(),
                ..SchemaMeta::default()
            },
        }),
        finite: None,
        meta: SchemaMeta {
            array_constraints: constraints.map(Box::new),
            validation_applicators: contains.map(|contains| {
                Box::new(ValidationApplicators {
                    contains: Some(contains),
                    ..ValidationApplicators::default()
                })
            }),
            source,
            ..SchemaMeta::default()
        },
    };
    (min_parts, Some(checks))
}

/// The most rest elements a body's `minItems` adds to its tuple type ahead of the repeated rest; the request validators check any count beyond them.
pub(crate) const MAX_FOLDED_REST_ELEMENTS: usize = 8;

/// What one part of a multipart body admits on the side that frames it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PartAdmits {
    /// Some value that side can carry.
    Value,
    /// Only null: the sending side refuses a null part, and a part decoded as text never decodes to null.
    OnlyNull(NullBound),
    /// No value at all.
    Nothing,
}

/// Whether a part projected to null alone admits null, or may admit nothing at all.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NullBound {
    /// The schema is plainly null alone, so it admits null.
    Exact,
    /// The projection, which reads neither `not`, `if`, nor `oneOf`'s exclusivity, bounds the schema by null, so it admits null or nothing.
    Upper,
}

/// What a schema admits by its projection alone, before the way its part is carried is considered.
fn projected_admits(schema: &SchemaNode, projector: &PrimitiveDomainProjector<'_>) -> PartAdmits {
    match projector.project(schema) {
        Projection::Known(Domain::EMPTY) => PartAdmits::Nothing,
        Projection::Known(Domain::NULL) if projector.plainly_null(schema, &mut HashSet::new()) => {
            PartAdmits::OnlyNull(NullBound::Exact)
        }
        Projection::Known(Domain::NULL) => PartAdmits::OnlyNull(NullBound::Upper),
        _ => PartAdmits::Value,
    }
}

impl FormFieldPlan {
    /// What this part admits on the side that sends it, the client or an MSW handler.
    /// A part carried as bytes under some media it admits, an upload or a `multipart/*` media oasts does not frame, takes the caller's bytes whatever its schema says, so it admits a value; a nested part's value is an array or an object, which it admits too.
    pub(crate) fn sent_admits(&self, projector: &PrimitiveDomainProjector<'_>) -> PartAdmits {
        let bytes = self
            .serialization
            .content_media()
            .is_some_and(|media| media.payloads.contains(&PayloadKind::Binary));
        if bytes {
            PartAdmits::Value
        } else {
            projected_admits(&self.schema, projector)
        }
    }
}

impl PositionalPartPlan {
    /// Whether request validation checks this part's value against its schema: a caller-named part of array-modelled form data, whose member key is the caller's, an upload and a nested part, whose value carries its own parts' wrappers and uploads, are not checked.
    pub(crate) fn checked(&self) -> bool {
        !matches!(self.naming, PartNaming::Caller)
            && !self.value.is_binary_upload()
            && self.value.nested.is_none()
    }
}

/// The array keywords and the closure of a multipart body ordered by position that decide how many parts its schema admits.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PositionalCounts {
    /// The `prefixItems` count, every entry of which oasts makes required.
    prefix_items: usize,
    min_items: usize,
    max_items: Option<usize>,
    /// Whether the schema admits no item past `prefixItems` (`items: false`), as opposed to a rest the client only leaves unsent because no `itemEncoding` describes it.
    closed: bool,
}

impl PositionalCounts {
    /// A stream of parts: one slot repeated, constrained by no count.
    const STREAM: Self = Self {
        prefix_items: 0,
        min_items: 0,
        max_items: None,
        closed: false,
    };

    /// How many parts every body carries, and why.
    fn needs(self) -> Needs {
        if self.min_items > 0 && self.min_items >= self.prefix_items {
            Needs {
                count: self.min_items,
                reason: NeedReason::MinItems,
            }
        } else if self.prefix_items > 0 {
            Needs {
                count: self.prefix_items,
                reason: NeedReason::PrefixItems,
            }
        } else {
            Needs {
                count: 1,
                reason: NeedReason::OnePart,
            }
        }
    }
}

/// The counts of a multipart body ordered by position, read from the same array keywords `positional_array_checks` turns into the parts check.
fn positional_counts(
    media: &MediaType,
    prefix_items: usize,
    projector: &PrimitiveDomainProjector<'_>,
) -> PositionalCounts {
    let constraints = projector
        .resolve_schema(&media.schema)
        .unwrap_or(&media.schema)
        .meta()
        .array_constraints
        .as_deref();
    let count = |value: u64| usize::try_from(value).unwrap_or(usize::MAX);
    PositionalCounts {
        prefix_items,
        min_items: constraints
            .and_then(|constraints| constraints.min_items)
            .map_or(0, count),
        max_items: constraints
            .and_then(|constraints| constraints.max_items)
            .map(count),
        closed: matches!(
            positional_shape(&media.schema, projector),
            PositionalShape::Slots {
                rest: PositionalRest::Forbidden,
                ..
            }
        ),
    }
}

/// How many parts every body carries (`count`), and why (`reason`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Needs {
    count: usize,
    reason: NeedReason,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum NeedReason {
    MinItems,
    PrefixItems,
    /// RFC 2046 §5.1.1: a multipart body carries at least one part.
    OnePart,
}

impl NeedReason {
    fn text(self) -> &'static str {
        match self {
            Self::MinItems => "minItems",
            Self::PrefixItems => "one per prefixItems entry, each required here",
            Self::OnePart => "a multipart body carries at least one part, per RFC 2046 §5.1.1",
        }
    }
}

impl Needs {
    fn text(self) -> String {
        let parts = if self.count == 1 { "part" } else { "parts" };
        format!(
            "it needs at least {} {parts} ({})",
            self.count,
            self.reason.text()
        )
    }
}

/// What caps the parts a body ordered by position may carry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CountLimit {
    MaxItems,
    Closed,
}

/// Why no body the client can send, or decode, satisfies the schema of a body ordered by position.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Refusal {
    /// The body needs more parts than it admits.
    Count {
        needs: Needs,
        most: usize,
        limit: CountLimit,
    },
    /// The schema admits later parts, but no `itemEncoding` describes one, so the client sends at most `sent`, fewer than the body needs.
    Unsendable { needs: Needs, sent: usize },
    /// Part `index` admits no value and every body needs it.
    Nothing { index: usize, needs: Needs },
}

impl Refusal {
    fn needs(self) -> Needs {
        match self {
            Self::Count { needs, .. }
            | Self::Unsendable { needs, .. }
            | Self::Nothing { needs, .. } => needs,
        }
    }

    fn text(self) -> String {
        match self {
            Self::Count { needs, most, limit } => format!(
                "{} and takes at most {most} ({})",
                needs.text(),
                match limit {
                    CountLimit::MaxItems => "maxItems",
                    CountLimit::Closed => "its prefixItems with no later item admitted",
                }
            ),
            Self::Unsendable { needs, sent } => format!(
                "{}, and the client sends at most {sent}, since no itemEncoding describes a later part",
                needs.text()
            ),
            Self::Nothing { index, needs } => format!(
                "part {index} admits no value and every body needs it ({})",
                needs.reason.text()
            ),
        }
    }
}

/// A part no call can carry: its value admits only null, or it is not validated and its value admits nothing; `caller_named` when it is a caller-named part of array-modelled form data, whose member the caller supplies.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DeadPart {
    admits: DeadValue,
    caller_named: bool,
}

/// What a part no call can carry admits.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DeadValue {
    OnlyNull(NullBound),
    Nothing,
}

impl NullBound {
    /// What a part projected to null alone admits, true whether it admits null or, for `Upper`, nothing.
    const fn clause(self) -> &'static str {
        match self {
            Self::Exact => "admits only null",
            Self::Upper => "admits no value other than null",
        }
    }

    /// The same, for a part a body encoded by name requires.
    const fn named_clause(self) -> &'static str {
        match self {
            Self::Exact => "whose value admits only null",
            Self::Upper => "whose schema admits no value other than null",
        }
    }
}

/// The first part a body encoded by name requires whose value admits only null, and how sure that is.
fn required_null_field<'a>(
    fields: &'a [FormFieldPlan],
    projector: &PrimitiveDomainProjector<'_>,
) -> Option<(&'a FormFieldPlan, NullBound)> {
    fields
        .iter()
        .filter(|field| field.required)
        .find_map(|field| match field.sent_admits(projector) {
            PartAdmits::OnlyNull(bound) => Some((field, bound)),
            PartAdmits::Value | PartAdmits::Nothing => None,
        })
}

impl DeadPart {
    /// What the dead part admits, `never` saying why null cannot be carried.
    fn clause(self, never: &str) -> String {
        match self.admits {
            DeadValue::OnlyNull(bound) => format!("{}, which {never}", bound.clause()),
            DeadValue::Nothing => "admits no value".to_owned(),
        }
    }

    /// The clause naming part `index` as dead, `never` saying why null cannot be carried.
    fn text(self, index: usize, never: &str) -> String {
        let member = "takes its name from a member the caller supplies, and that member";
        let subject = match (self.caller_named, self.admits) {
            (false, _) => format!("part {index}"),
            (true, DeadValue::OnlyNull(_)) => format!("part {index} {member}'s value"),
            (true, DeadValue::Nothing) => format!("part {index} {member}"),
        };
        format!("{subject} {}", self.clause(never))
    }
}

/// The clause naming the part a stream of parts carries as dead, `never` saying why null cannot be carried.
pub(crate) fn dead_stream_part(naming: &PartNaming, dead: DeadPart, never: &str) -> String {
    let clause = dead.clause(never);
    match naming {
        PartNaming::Named(name) => format!("the part '{name}' its items carry {clause}"),
        PartNaming::Caller => format!("the member each item names its part by {clause}"),
        PartNaming::Unnamed => format!("its item schema {clause}"),
    }
}

/// The way no item of a stream of parts can be sent, if none can, as its sending side sees it, the client or an MSW handler: every stream needs one part (RFC 2046 §5.1.1), and no streamed part is validated, so an item admitting no value leaves the stream no part to carry, as an item admitting only null does.
pub(crate) fn dead_stream_slot(
    part: &PositionalPartPlan,
    projector: &PrimitiveDomainProjector<'_>,
) -> Option<DeadPart> {
    let slot = SlotFact {
        checked: false,
        ..SlotFact::sent(part, projector)
    };
    match positional_inhabitance(PositionalCounts::STREAM, &[], Some(slot)) {
        Inhabitance::Dead { part, .. } => Some(part),
        Inhabitance::Inhabited | Inhabitance::NoPart | Inhabitance::Refused(_) => None,
    }
}

/// What one slot of a multipart body ordered by position admits, whether a value it refuses is refused by validation (`checked`) or reaches the encoder, and whether the caller supplies the member naming it (`caller_named`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SlotFact {
    admits: PartAdmits,
    checked: bool,
    caller_named: bool,
}

impl SlotFact {
    fn sent(part: &PositionalPartPlan, projector: &PrimitiveDomainProjector<'_>) -> Self {
        Self {
            admits: part.value.sent_admits(projector),
            checked: part.checked(),
            caller_named: matches!(part.naming, PartNaming::Caller),
        }
    }

    /// The way no call can carry this slot, if none can: only null, which is never sent, or, for a slot validation does not check, nothing at all.
    fn dead(self) -> Option<DeadPart> {
        let admits = match (self.admits, self.checked) {
            (PartAdmits::OnlyNull(bound), _) => DeadValue::OnlyNull(bound),
            (PartAdmits::Nothing, false) => DeadValue::Nothing,
            (PartAdmits::Value, _) | (PartAdmits::Nothing, true) => return None,
        };
        Some(DeadPart {
            admits,
            caller_named: self.caller_named,
        })
    }

    /// Whether the slot's schema admits no value, which its validator refuses.
    fn refused(self) -> bool {
        self.admits == PartAdmits::Nothing && self.checked
    }

    /// Whether the slot's validator may refuse its every value: it admits null at most, and may admit nothing.
    fn may_refuse_all(self) -> bool {
        self.admits == PartAdmits::OnlyNull(NullBound::Upper) && self.checked
    }
}

/// Which type-correct calls request validation refuses before the encoder runs: by their part count, since a `minItems` above the tuple type's folded length leaves shorter tuples type-correct and `maxItems` never bounds the tuple type, or, with `possibly_all`, possibly all of them, since a needed part it checks admits null at most and may admit nothing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CountEscapes {
    fewer_than: Option<usize>,
    more_than: Option<usize>,
    possibly_all: bool,
}

/// The tail of a warning whose every type-correct call fails with outcome `request-encode`, request validation refusing none of them first.
const ENCODE_TAIL: &str = "every call with this body fails with outcome \"request-encode\"";

/// What the encoder does with a payload typed for another media type of the body, which a call can pass beside a media range because every `contentType` is then typed `string`: it refuses one that is not `shape`, the shape it reads parts from, and may send one that is.
fn other_payload(shape: &str) -> String {
    format!(
        "a payload typed for another of the request body's media types fails with outcome \"request-encode\" unless it is {shape}, in which case it may be sent"
    )
}

/// The consequences that close a warning beside a media range: `own`, what every call passing this media type's own payload does, then what a payload typed for another media type does, `shape` the shape the encoder reads parts from.
/// A semicolon sets them off from the reason before them, whose own clauses may run on with "and" and "since".
fn beside_range(own: &str, shape: &str) -> String {
    format!(
        "; {own}, and since the call's contentType is typed string beside a media range, {}",
        other_payload(shape)
    )
}

/// What every call passing the own payload of a media type beside a media range does when no body of it can be sent.
const OWN_PAYLOAD_ENCODE: &str = "every call that selects this media type with a payload of its type fails with outcome \"request-encode\"";

/// The tail of a warning whose every type-correct call request validation may refuse, and whose every call it passes fails with outcome `request-encode`.
const VALIDATION_OR_ENCODE_TAIL: &str = "every call with this body fails with outcome \"request-validation\" where request validation refuses it first, and otherwise with outcome \"request-encode\"";

impl CountEscapes {
    /// The tail of a warning whose every type-correct call fails with outcome `request-encode` once request validation passes it; `compared` names the body's keywords comparing part values, which request validation also refuses a call for first.
    fn request_encode_tail(self, compared: Option<&str>) -> String {
        if self.possibly_all {
            return VALIDATION_OR_ENCODE_TAIL.to_owned();
        }
        let parts = |last: usize| if last == 1 { "part" } else { "parts" };
        let count = match (self.fewer_than, self.more_than) {
            (None, None) => None,
            (Some(fewer), None) => Some(format!("with fewer than {fewer} {}", parts(fewer))),
            (None, Some(more)) => Some(format!("with more than {more} {}", parts(more))),
            (Some(fewer), Some(more)) => Some(format!(
                "with fewer than {fewer} or more than {more} {}",
                parts(more)
            )),
        };
        let values = compared.map(|keywords| format!("whose parts fail {keywords}"));
        let refused = match (count, values) {
            (None, None) => return ENCODE_TAIL.to_owned(),
            (Some(clause), None) | (None, Some(clause)) => clause,
            (Some(count), Some(values)) => format!("{count} or {values}"),
        };
        format!(
            "request validation refuses a call {refused} first, and every other call with this body fails with outcome \"request-encode\""
        )
    }
}

/// The keywords of a body's parts check that compare part values, `uniqueItems` and `contains`, which `positional_array_checks` keeps only where every part value can be compared.
fn compared_keywords(checks: Option<&SchemaNode>) -> Option<&'static str> {
    let meta = checks?.meta();
    let unique = meta
        .array_constraints
        .as_deref()
        .is_some_and(|constraints| constraints.unique_items);
    let contains = meta
        .validation_applicators
        .as_deref()
        .is_some_and(|applicators| applicators.contains.is_some());
    match (unique, contains) {
        (true, true) => Some("uniqueItems or contains"),
        (true, false) => Some("uniqueItems"),
        (false, true) => Some("contains"),
        (false, false) => None,
    }
}

/// Whether a multipart body ordered by position admits a body its side can frame and its schema accepts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Inhabitance {
    Inhabited,
    /// No slot at all, so no part can be framed and a multipart body carries at least one (RFC 2046 §5.1.1).
    NoPart,
    /// Part `index` is dead and every body needs it; `refusal` says whether no body satisfies the schema either, and `escapes` which type-correct calls validation refuses first when it does not.
    Dead {
        index: usize,
        part: DeadPart,
        needs: Needs,
        refusal: Option<Refusal>,
        escapes: CountEscapes,
    },
    /// Every slot every body needs can be framed, but no body that can be framed satisfies the schema.
    Refused(Refusal),
}

/// Classifies a multipart body ordered by position, or a stream of parts, from its counts and the facts of its planned slots, the rest slot at the first position past the prefix.
/// Every body needs `counts.needs()` parts, which is what the tuple type makes required, as far as it folds a `minItems`; so a slot is needed exactly when its position is below that count.
fn positional_inhabitance(
    counts: PositionalCounts,
    prefix: &[SlotFact],
    rest: Option<SlotFact>,
) -> Inhabitance {
    let sent = prefix.len();
    if sent == 0 && rest.is_none() {
        return Inhabitance::NoPart;
    }
    let needs = counts.needs();
    let needed = || {
        prefix
            .iter()
            .copied()
            .chain(rest)
            .enumerate()
            .take_while(|(index, _)| *index < needs.count)
    };
    let most = counts
        .max_items
        .into_iter()
        .map(|max| (max, CountLimit::MaxItems))
        .chain(counts.closed.then_some((sent, CountLimit::Closed)))
        .min_by_key(|(most, _)| *most);
    let refusal = most
        .filter(|(most, _)| needs.count > *most)
        .map(|(most, limit)| Refusal::Count { needs, most, limit })
        .or_else(|| {
            needed()
                .find(|(_, slot)| slot.refused())
                .map(|(index, _)| Refusal::Nothing { index, needs })
        })
        .or_else(|| {
            (rest.is_none() && !counts.closed && needs.count > sent)
                .then_some(Refusal::Unsendable { needs, sent })
        });
    let dead = needed().find_map(|(index, slot)| slot.dead().map(|part| (index, part)));
    match dead {
        Some((index, part)) => Inhabitance::Dead {
            index,
            part,
            needs,
            refusal,
            escapes: CountEscapes {
                fewer_than: (rest.is_some() && counts.min_items > sent + MAX_FOLDED_REST_ELEMENTS)
                    .then_some(counts.min_items),
                more_than: counts.max_items.filter(|max| rest.is_some() || sent > *max),
                possibly_all: needed().any(|(_, slot)| slot.may_refuse_all()),
            },
        },
        None => refusal.map_or(Inhabitance::Inhabited, Inhabitance::Refused),
    }
}

/// The diagnostics of a streamed response item without the warnings about its nested bodies (OASTS5119, OASTS5121, OASTS5209), which a nested body inside a streamed item does not get: its failure ends the stream once it is read, which those warnings do not word.
fn without_nested_inhabitance(item: DiagnosticSink) -> impl Iterator<Item = Diagnostic> {
    item.into_vec().into_iter().filter(|diagnostic| {
        ![
            CODE_MULTIPART_BODY_UNSENDABLE,
            CODE_POSITIONAL_BODY_UNSATISFIABLE,
            CODE_RESPONSE_BODY_UNSATISFIABLE,
        ]
        .contains(&diagnostic.code)
    })
}

/// The shape the encoder of a body ordered by position reads parts from.
const ARRAY_PAYLOAD: &str = "an array";

/// The shape the encoder of a body encoded by name reads parts from, which refuses an array.
const OBJECT_PAYLOAD: &str = "an object other than an array";

/// The shapes the encoder of a body streamed by `itemSchema` reads parts from: a `ReadableStream` one chunk per part, and an iterable or async iterable one item per part, a string excluded.
const STREAM_PAYLOAD: &str =
    "a ReadableStream, or an iterable or async iterable other than a string";

/// Why the client never carries a null part it sends.
const CLIENT_NEVER_SENDS: &str = "the client never sends as a part";

/// Warns on a request body encoded by position, from its planned parts, that no call can send (OASTS5119) or that no body the client can send satisfies (OASTS5121).
/// Where the client never calls the body's checks (`checks`), no text says request validation refuses a call.
fn diagnose_positional_inhabitance(
    media: &MediaType,
    parts: &PositionalPartsPlan,
    checks: MemberChecks,
    projector: &PrimitiveDomainProjector<'_>,
    sink: &mut DiagnosticSink,
) {
    let counts = positional_counts(media, parts.required, projector);
    // A slot whose check the client never calls is unchecked like any other: a value it admits nothing for leaves no type-correct call a body to send.
    let fact = |part: &PositionalPartPlan| {
        let fact = SlotFact::sent(part, projector);
        SlotFact {
            checked: fact.checked && checks == MemberChecks::Called,
            ..fact
        }
    };
    let prefix = parts.prefix.iter().map(fact).collect::<Vec<_>>();
    let rest = parts.rest.as_ref().map(fact);
    let lead = format!(
        "request body media '{}' is encoded by position but",
        media.full
    );
    let (code, message) = match (positional_inhabitance(counts, &prefix, rest), checks) {
        (Inhabitance::Inhabited, _) => return,
        (Inhabitance::NoPart, MemberChecks::Declared) => (
            CODE_MULTIPART_BODY_UNSENDABLE,
            format!(
                "{lead} its schema admits no part, and a multipart body carries at least one part (RFC 2046 §5.1.1){}",
                beside_range(OWN_PAYLOAD_ENCODE, ARRAY_PAYLOAD)
            ),
        ),
        (Inhabitance::NoPart, MemberChecks::Called) if counts.min_items == 0 => (
            CODE_MULTIPART_BODY_UNSENDABLE,
            format!(
                "{lead} its schema admits no part, and a multipart body carries at least one part (RFC 2046 §5.1.1), so every call with this body fails with outcome \"request-encode\""
            ),
        ),
        (Inhabitance::NoPart, MemberChecks::Called) => (
            CODE_MULTIPART_BODY_UNSENDABLE,
            format!(
                "{lead} its schema admits no part, and a multipart body carries at least one part (RFC 2046 §5.1.1), so request validation refuses every call with this body (minItems {}), and without it every call fails with outcome \"request-encode\"",
                counts.min_items
            ),
        ),
        (
            Inhabitance::Dead {
                index,
                part,
                needs,
                refusal: Some(refusal),
                ..
            },
            MemberChecks::Called,
        ) => (
            CODE_MULTIPART_BODY_UNSENDABLE,
            format!(
                "{lead} {}, and every body needs part {index} ({}), while no body the client can send satisfies its schema: {}, so request validation refuses every call with this body, and without it every call fails with outcome \"request-encode\"",
                part.text(index, CLIENT_NEVER_SENDS),
                needs.reason.text(),
                refusal.text()
            ),
        ),
        (
            Inhabitance::Dead {
                index,
                part,
                needs,
                refusal: None,
                escapes,
            },
            MemberChecks::Called,
        ) => (
            CODE_MULTIPART_BODY_UNSENDABLE,
            format!(
                "{lead} {}, and every body needs part {index} ({}), so {}",
                part.text(index, CLIENT_NEVER_SENDS),
                needs.reason.text(),
                escapes.request_encode_tail(compared_keywords(parts.checks.as_ref()))
            ),
        ),
        // No check of the body runs, so a needed part no call can carry fails the encoder whatever else the schema refuses.
        (
            Inhabitance::Dead {
                index, part, needs, ..
            },
            MemberChecks::Declared,
        ) => (
            CODE_MULTIPART_BODY_UNSENDABLE,
            format!(
                "{lead} {}, and every body needs part {index} ({}){}",
                part.text(index, CLIENT_NEVER_SENDS),
                needs.reason.text(),
                beside_range(OWN_PAYLOAD_ENCODE, ARRAY_PAYLOAD)
            ),
        ),
        (Inhabitance::Refused(refusal), MemberChecks::Called) => (
            CODE_POSITIONAL_BODY_UNSATISFIABLE,
            format!(
                "{lead} no body the client can send satisfies its schema: {}, so request validation refuses every call with this body, and without it the call sends parts its schema refuses",
                refusal.text()
            ),
        ),
        (Inhabitance::Refused(refusal), MemberChecks::Declared) => (
            CODE_POSITIONAL_BODY_UNSATISFIABLE,
            format!(
                "{lead} no body the client can send satisfies its schema: {}; request validation does not check this media type beside a media range, so every call that selects it with a payload of its type sends parts its schema refuses, and since the call's contentType is typed string there, {}",
                refusal.text(),
                other_payload(ARRAY_PAYLOAD)
            ),
        ),
    };
    sink.push(source_diagnostic(
        code,
        message,
        &media.source,
        Severity::Warning,
    ));
}

/// How a top-level request body frames its parts, which decides whether the nested bodies of those parts are warned about (OASTS5119, OASTS5121) and which calls those warnings name.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum NestedScope<'a> {
    /// No part is framed with its nested body as those warnings word it: a body planned as anything but multipart parts, such as a `+json` key planned as one JSON value or a body marked as a byte stream, frames no part, and a stream of parts frames each part once it is read, whose failure ends the stream.
    Unframed,
    /// Every part is framed when the call encodes the body, from a payload of the media type's own type.
    Framed,
    /// Every part is framed when the call encodes the body, but beside a media range, where every `contentType` is typed `string`, so a call can also pass a payload typed for another media type: `media` is the top-level media type and `shape` the shape its encoder reads parts from.
    BesideRange { media: &'a str, shape: &'static str },
}

impl<'a> NestedScope<'a> {
    /// The scope of the parts of `media`, planned as `plan`, whose checks the client calls as `checks`; the planner decides it, so a body is diagnosed exactly as it is sent.
    /// Only a body encoded by position, array-modelled form data included, and form data encoded by name frame their parts when the call encodes them.
    fn of(media: &'a MediaType, plan: &BodyPlan, checks: MemberChecks) -> Self {
        match (plan, checks) {
            (BodyPlan::PositionalMultipart { .. }, MemberChecks::Declared) => Self::BesideRange {
                media: &media.full,
                shape: ARRAY_PAYLOAD,
            },
            (BodyPlan::Multipart { .. }, MemberChecks::Declared) => Self::BesideRange {
                media: &media.full,
                shape: OBJECT_PAYLOAD,
            },
            (
                BodyPlan::PositionalMultipart { .. } | BodyPlan::Multipart { .. },
                MemberChecks::Called,
            ) => Self::Framed,
            (
                BodyPlan::Json { .. }
                | BodyPlan::TopLevelText { .. }
                | BodyPlan::TopLevelBinary { .. }
                | BodyPlan::TopLevelStream { .. }
                | BodyPlan::Sequence { .. }
                | BodyPlan::FormUrlencoded { .. }
                | BodyPlan::MultipartSequence { .. }
                | BodyPlan::ContentTypeDiscriminated { .. },
                _,
            ) => Self::Unframed,
        }
    }

    /// The consequences that close a warning on the nested body of part `label`, which no call sending that part can send.
    /// Beside a range the calls are named by the nested body rather than by `label`, the part's index or name within its own parent, which the top-level media type's payload need not carry at that index or name.
    fn encode_tail(self, label: &str) -> String {
        match self {
            Self::BesideRange { media, shape } => beside_range(
                &format!(
                    "every call that selects request body media '{media}' with a payload of its type and sends this nested body fails with outcome \"request-encode\""
                ),
                shape,
            ),
            Self::Unframed | Self::Framed => {
                format!(
                    ", so every call that sends part {label} fails with outcome \"request-encode\""
                )
            }
        }
    }
}

/// Warns on the nested body of request part `label` (§4.15.2), framed under `nested`, that no call sending the part can send (OASTS5119) or whose every body the client can send its schema refuses (OASTS5121); nested parts are never validated, so the warning names what the encoder does, scoped to the calls that send the part.
fn diagnose_nested_inhabitance(
    nested: &MediaType,
    parts: &PositionalPartsPlan,
    label: &str,
    scope: NestedScope<'_>,
    source: &SourceRef,
    projector: &PrimitiveDomainProjector<'_>,
    sink: &mut DiagnosticSink,
) {
    let counts = positional_counts(nested, parts.required, projector);
    let prefix = parts
        .prefix
        .iter()
        .map(|part| SlotFact::sent(part, projector))
        .collect::<Vec<_>>();
    let rest = parts
        .rest
        .as_ref()
        .map(|part| SlotFact::sent(part, projector));
    let lead = format!(
        "the nested '{}' body of multipart part {label} is encoded by position but",
        nested.full
    );
    let encode = scope.encode_tail(label);
    let (code, message) = match positional_inhabitance(counts, &prefix, rest) {
        Inhabitance::Inhabited => return,
        Inhabitance::NoPart => (
            CODE_MULTIPART_BODY_UNSENDABLE,
            format!(
                "{lead} its schema admits no part, and a multipart body carries at least one part (RFC 2046 §5.1.1){encode}"
            ),
        ),
        Inhabitance::Dead {
            index, part, needs, ..
        } => (
            CODE_MULTIPART_BODY_UNSENDABLE,
            format!(
                "{lead} {}, and every nested body needs part {index} ({}){encode}",
                part.text(index, CLIENT_NEVER_SENDS),
                needs.reason.text()
            ),
        ),
        Inhabitance::Refused(refusal) => (
            CODE_POSITIONAL_BODY_UNSATISFIABLE,
            format!(
                "{lead} no body the client can send satisfies its schema: {}, and nested parts are not validated, so every call that sends part {label} sends a nested body its schema refuses",
                refusal.text()
            ),
        ),
    };
    push_once(
        sink,
        source_diagnostic(code, message, source, Severity::Warning),
    );
}

/// Warns on a `multipart/form-data` body encoded by name, in any OpenAPI version, whose required part admits only null, which the client never sends, so no call can send it (OASTS5119); where a required part also admits no value and the client calls the body's checks (`checks`), request validation refuses every call first.
fn diagnose_named_inhabitance(
    media: &MediaType,
    checks: MemberChecks,
    projector: &PrimitiveDomainProjector<'_>,
    sink: &mut DiagnosticSink,
) {
    let fields = form_fields(media, FieldFraming::ByName, projector);
    let required = |admits: PartAdmits| {
        fields
            .iter()
            .find(|field| field.required && field.sent_admits(projector) == admits)
    };
    let Some((null, bound)) = required_null_field(&fields, projector) else {
        return;
    };
    let tail = match (
        checks,
        required(PartAdmits::Nothing),
        required(PartAdmits::OnlyNull(NullBound::Upper)),
    ) {
        (MemberChecks::Called, Some(nothing), _) => format!(
            ", and part '{}' admits no value, so request validation refuses every call with this body, and without it every call fails with outcome \"request-encode\"",
            nothing.name
        ),
        (MemberChecks::Called, None, Some(_)) => format!(", so {VALIDATION_OR_ENCODE_TAIL}"),
        (MemberChecks::Called, None, None) => format!(", so {ENCODE_TAIL}"),
        (MemberChecks::Declared, _, _) => beside_range(OWN_PAYLOAD_ENCODE, OBJECT_PAYLOAD),
    };
    sink.push(source_diagnostic(
        CODE_MULTIPART_BODY_UNSENDABLE,
        format!(
            "request body media '{}' requires part '{}', {}, which {CLIENT_NEVER_SENDS}{tail}",
            media.full,
            null.name,
            bound.named_clause()
        ),
        &media.source,
        Severity::Warning,
    ));
}

/// Why a declared part header of a positional part is never sent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SkippedPartHeader {
    NotToken,
    Content,
    Duplicate,
    Structured,
    TransferEncoding,
}

impl SkippedPartHeader {
    fn reason(self) -> &'static str {
        match self {
            Self::NotToken => "its name is not an HTTP field name token (RFC 9110 §5.6.2)",
            Self::Content => {
                "it is declared with content, and a part header is sent only from a schema"
            }
            Self::Duplicate => "an earlier header of this part has the same name ignoring case",
            Self::Structured => {
                "its schema admits an object or an array, which a header value cannot carry"
            }
            Self::TransferEncoding => {
                "it admits a Content-Transfer-Encoding other than 7bit, 8bit or binary"
            }
        }
    }
}

struct PartHeaders<'a> {
    sent: Vec<PartHeaderPlan>,
    skipped: Vec<SkippedHeader<'a>>,
}

struct SkippedHeader<'a> {
    name: &'a str,
    header: &'a EncodingHeader,
    skip: SkippedPartHeader,
}

/// The part headers an Encoding Object declares for a positional part, as the ones the caller supplies and the ones never sent.
/// Content-Type is the part's media type, not a header the Encoding Object sets (§4.15.1.1), and a header whose schema is `false` must never be present, so both are left out silently.
fn part_headers<'a>(
    encoding: Option<&'a EncodingObject>,
    projector: &PrimitiveDomainProjector<'_>,
) -> PartHeaders<'a> {
    let mut plans = Vec::new();
    let mut skipped = Vec::new();
    let Some(encoding) = encoding else {
        return PartHeaders {
            sent: plans,
            skipped,
        };
    };
    let mut seen = HashSet::new();
    for (name, header) in &encoding.headers {
        if name.eq_ignore_ascii_case("content-type")
            || matches!(
                projector
                    .resolve_schema(&header.schema)
                    .unwrap_or(&header.schema),
                SchemaNode::Never { .. }
            )
        {
            continue;
        }
        let first = seen.insert(name.to_ascii_lowercase());
        let skip = if name.is_empty() || !name.bytes().all(crate::media::is_tchar) {
            Some(SkippedPartHeader::NotToken)
        } else if header.content_media_type.is_some() {
            Some(SkippedPartHeader::Content)
        } else if !first {
            Some(SkippedPartHeader::Duplicate)
        } else if matches!(
            projector.project(&header.schema),
            Projection::Known(domain) if domain.contains(Domain::OBJECT) || domain.contains(Domain::ARRAY)
        ) {
            Some(SkippedPartHeader::Structured)
        } else if name.eq_ignore_ascii_case("content-transfer-encoding")
            && finite_string_values(&header.schema, projector).is_some_and(|values| {
                values.is_empty() || values.iter().any(|value| !admitted_cte(value))
            })
        {
            Some(SkippedPartHeader::TransferEncoding)
        } else {
            None
        };
        match skip {
            Some(skip) => skipped.push(SkippedHeader { name, header, skip }),
            None => plans.push(PartHeaderPlan {
                name: name.clone(),
                required: header.required,
                schema: header.schema.clone(),
            }),
        }
    }
    PartHeaders {
        sent: plans,
        skipped,
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FormProperty<'schema> {
    pub(crate) name: &'schema str,
    pub(crate) schema: Cow<'schema, SchemaNode>,
    pub(crate) required: bool,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum FormProperties<'schema> {
    Object(&'schema [(String, SchemaNode, crate::ir::PropMeta)]),
    Collected(Vec<FormProperty<'schema>>),
}

pub(crate) enum FormPropertiesIter<'schema> {
    Object(std::slice::Iter<'schema, (String, SchemaNode, crate::ir::PropMeta)>),
    Collected(std::vec::IntoIter<FormProperty<'schema>>),
}

impl<'schema> Iterator for FormPropertiesIter<'schema> {
    type Item = FormProperty<'schema>;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Object(properties) => {
                properties.next().map(|(name, schema, meta)| FormProperty {
                    name,
                    schema: Cow::Borrowed(schema),
                    required: meta.required,
                })
            }
            Self::Collected(properties) => properties.next(),
        }
    }
}

impl<'schema> IntoIterator for FormProperties<'schema> {
    type Item = FormProperty<'schema>;
    type IntoIter = FormPropertiesIter<'schema>;

    fn into_iter(self) -> Self::IntoIter {
        match self {
            Self::Object(properties) => FormPropertiesIter::Object(properties.iter()),
            Self::Collected(properties) => FormPropertiesIter::Collected(properties.into_iter()),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum FormPropertiesError {
    /// The schema constrains nothing — absent, `{}`, or an unsupported construct. The document is
    /// valid; it just says nothing this encoding can correlate.
    Unconstrained,
    /// The schema positively excludes an object, so the document contradicts the encoding.
    NotObject,
}

/// Collects the named fields a flat form encoding can correlate with wire names.
///
/// `allOf` is a conjunction, so a property required by any branch is required by the result.
/// `oneOf` and `anyOf` are alternatives, so a property is required only when every branch declares
/// it as required. First occurrence order is preserved across both branch and property traversal;
/// the hash map is lookup-only and never contributes iteration order.
pub(crate) fn collect_form_properties<'schema, 'ir>(
    schema: &'schema SchemaNode,
    projector: &'schema PrimitiveDomainProjector<'ir>,
) -> Result<FormProperties<'schema>, FormPropertiesError>
where
    'ir: 'schema,
{
    // An absent schema, `{}`, and an unsupported construct all reach here projecting to the full
    // domain: the document is valid and simply says nothing, which is a different fact from a
    // schema that says "string" where the encoding needs named properties. Only the latter can be
    // called a contradiction, so only the latter refuses.
    match projector.project(schema) {
        Projection::Known(domain)
            if domain_is_required_with_optional_null(domain, Domain::OBJECT) => {}
        Projection::Known(Domain::FULL) | Projection::Unsupported => {
            return Err(FormPropertiesError::Unconstrained);
        }
        Projection::Known(_) => return Err(FormPropertiesError::NotObject),
    }
    collect_form_properties_inner(schema, projector, &mut HashSet::new())
}

fn collect_form_properties_inner<'schema, 'ir>(
    schema: &'schema SchemaNode,
    projector: &'schema PrimitiveDomainProjector<'ir>,
    visiting: &mut HashSet<usize>,
) -> Result<FormProperties<'schema>, FormPropertiesError>
where
    'ir: 'schema,
{
    match schema {
        SchemaNode::Ref { target, .. } => {
            let Some(index) =
                schema_index(&projector.indices, &target.source_id, &target.json_pointer)
            else {
                return Ok(FormProperties::Collected(Vec::new()));
            };
            if !visiting.insert(index) {
                return Ok(FormProperties::Collected(Vec::new()));
            }
            let properties = projector.schemas.get(index).map_or_else(
                || Ok(FormProperties::Collected(Vec::new())),
                |resolved| collect_form_properties_inner(&resolved.schema, projector, visiting),
            );
            visiting.remove(&index);
            properties
        }
        SchemaNode::Object { properties, .. } => Ok(FormProperties::Object(properties)),
        SchemaNode::AllOf { branches, .. } => {
            merge_form_property_branches(branches, projector, visiting, FormPropertyMerge::AllOf)
        }
        SchemaNode::OneOf { branches, .. } | SchemaNode::AnyOf { branches, .. } => {
            merge_form_property_branches(branches, projector, visiting, FormPropertyMerge::AnyOf)
        }
        SchemaNode::Primitive { .. }
        | SchemaNode::Finite { .. }
        | SchemaNode::Array { .. }
        | SchemaNode::Tuple { .. }
        | SchemaNode::Any { .. }
        | SchemaNode::Never { .. }
        | SchemaNode::Unknown { .. } => Ok(FormProperties::Collected(Vec::new())),
    }
}

#[derive(Clone, Copy)]
enum FormPropertyMerge {
    AllOf,
    AnyOf,
}

fn merge_form_property_branches<'schema, 'ir>(
    branches: &'schema [SchemaNode],
    projector: &'schema PrimitiveDomainProjector<'ir>,
    visiting: &mut HashSet<usize>,
    merge: FormPropertyMerge,
) -> Result<FormProperties<'schema>, FormPropertiesError>
where
    'ir: 'schema,
{
    let mut merged = Vec::<FormProperty<'schema>>::new();
    let mut slot_by_name = HashMap::<&'schema str, usize>::new();
    let mut required_counts = Vec::<usize>::new();
    let mut present_counts = Vec::<usize>::new();
    for branch in branches {
        let properties = collect_form_properties_inner(branch, projector, visiting)?;
        for property in properties.into_iter() {
            if let Some(&slot) = slot_by_name.get(property.name) {
                if !schemas_structurally_equal(
                    merged[slot].schema.as_ref(),
                    property.schema.as_ref(),
                ) {
                    merge_form_property_schema(&mut merged[slot].schema, property.schema, merge);
                }
                present_counts[slot] += 1;
                required_counts[slot] += usize::from(property.required);
                if matches!(merge, FormPropertyMerge::AllOf) {
                    merged[slot].required |= property.required;
                }
            } else {
                let slot = merged.len();
                slot_by_name.insert(property.name, slot);
                required_counts.push(usize::from(property.required));
                present_counts.push(1);
                merged.push(property);
            }
        }
    }
    if matches!(merge, FormPropertyMerge::AnyOf) {
        for (slot, property) in merged.iter_mut().enumerate() {
            property.required =
                present_counts[slot] == branches.len() && required_counts[slot] == branches.len();
        }
    }
    Ok(FormProperties::Collected(merged))
}

fn merge_form_property_schema<'schema>(
    existing: &mut Cow<'schema, SchemaNode>,
    incoming: Cow<'schema, SchemaNode>,
    merge: FormPropertyMerge,
) {
    match (merge, &mut *existing) {
        (FormPropertyMerge::AllOf, Cow::Owned(SchemaNode::AllOf { branches, .. }))
        | (FormPropertyMerge::AnyOf, Cow::Owned(SchemaNode::AnyOf { branches, .. })) => {
            branches.push(incoming.into_owned());
            return;
        }
        _ => {}
    }
    let previous = std::mem::replace(
        existing,
        Cow::Owned(SchemaNode::Any {
            meta: SchemaMeta::default(),
        }),
    )
    .into_owned();
    *existing = Cow::Owned(match merge {
        FormPropertyMerge::AllOf => SchemaNode::AllOf {
            branches: vec![previous, incoming.into_owned()],
            meta: SchemaMeta::default(),
        },
        FormPropertyMerge::AnyOf => SchemaNode::AnyOf {
            branches: vec![previous, incoming.into_owned()],
            discriminator: None,
            meta: SchemaMeta::default(),
        },
    });
}

/// Whether two branches' declarations of one property name describe the same thing.
///
/// Provenance and prose are cleared first. Two branches documenting the same field with different
/// wording describe the same field, and refusing over a `description` would reject documents whose
/// only sin is being written twice. What survives the clearing — type, constraints, applicators —
/// is what decides the encoding and the emitted type, so a difference there is a real conflict.
fn schemas_structurally_equal(left: &SchemaNode, right: &SchemaNode) -> bool {
    let mut left = left.clone();
    let mut right = right.clone();
    clear_schema_provenance(&mut left);
    clear_schema_provenance(&mut right);
    left == right
}

fn clear_schema_provenance(schema: &mut SchemaNode) {
    let meta = match schema {
        SchemaNode::Ref { meta, .. }
        | SchemaNode::Primitive { meta, .. }
        | SchemaNode::Finite { meta, .. }
        | SchemaNode::Object { meta, .. }
        | SchemaNode::Array { meta, .. }
        | SchemaNode::Tuple { meta, .. }
        | SchemaNode::AllOf { meta, .. }
        | SchemaNode::OneOf { meta, .. }
        | SchemaNode::AnyOf { meta, .. }
        | SchemaNode::Any { meta }
        | SchemaNode::Never { meta }
        | SchemaNode::Unknown { meta, .. } => meta,
    };
    meta.source = SourceRef::default();
    meta.docs = crate::ir::SchemaDocs::default();
    if let Some(applicators) = meta.validation_applicators.as_deref_mut() {
        for nested in applicators
            .not
            .iter_mut()
            .chain(applicators.property_names.iter_mut())
            .chain(applicators.unevaluated_properties.iter_mut())
            .chain(applicators.unevaluated_items.iter_mut())
        {
            clear_schema_provenance(nested);
        }
        for pattern in &mut applicators.pattern_properties {
            clear_schema_provenance(&mut pattern.schema);
        }
        if let Some(contains) = applicators.contains.as_deref_mut() {
            clear_schema_provenance(&mut contains.schema);
        }
        for (_, dependent) in &mut applicators.dependent_schemas {
            clear_schema_provenance(dependent);
        }
        if let Some(conditional) = applicators.conditional.as_deref_mut() {
            clear_schema_provenance(&mut conditional.condition);
            if let Some(then_schema) = conditional.then_schema.as_deref_mut() {
                clear_schema_provenance(then_schema);
            }
            if let Some(else_schema) = conditional.else_schema.as_deref_mut() {
                clear_schema_provenance(else_schema);
            }
        }
    }
    match schema {
        SchemaNode::Object {
            properties,
            additional_properties,
            ..
        } => {
            for (_, property, _) in properties {
                clear_schema_provenance(property);
            }
            if let AdditionalProperties::Allowed(Some(additional))
            | AdditionalProperties::Schema(additional) = additional_properties
            {
                clear_schema_provenance(additional);
            }
        }
        SchemaNode::Array { items, .. } => clear_schema_provenance(items),
        SchemaNode::Tuple {
            prefix_items, rest, ..
        } => {
            for item in prefix_items {
                clear_schema_provenance(item);
            }
            if let crate::ir::TupleRest::Schema(rest) = rest {
                clear_schema_provenance(rest);
            }
        }
        SchemaNode::AllOf { branches, .. } => {
            for branch in branches {
                clear_schema_provenance(branch);
            }
        }
        SchemaNode::OneOf {
            branches,
            discriminator,
            ..
        }
        | SchemaNode::AnyOf {
            branches,
            discriminator,
            ..
        } => {
            for branch in branches {
                clear_schema_provenance(branch);
            }
            if let Some(discriminator) = discriminator.as_deref_mut() {
                discriminator.source = SourceRef::default();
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

fn field_plan(
    property: &FormProperty<'_>,
    encoding: Option<&EncodingObject>,
    media: &MediaType,
    framing: FieldFraming,
    position: PartPosition,
    projector: &PrimitiveDomainProjector<'_>,
) -> FormFieldPlan {
    let multipart = framing != FieldFraming::Urlencoded;
    let schema = property.schema.as_ref();
    let style_applicable = encoding.is_some_and(|encoding| {
        (!multipart || media.oas_version >= OasVersion::V3_1) && encoding.has_rfc6570_fields()
    });
    // The scalar a part sent by its value carries in its text, which its whole schema, admitting an object or an array too, does not say.
    let (serialization, wrapper, text_scalar) = if style_applicable {
        // `style_applicable` can be true only through `Option::is_some_and` above.
        let encoding = encoding.expect("style applicability requires an Encoding Object");
        let style = encoding.style.unwrap_or(ParamStyle::Form);
        (
            FieldSerializationPlan::Style {
                style,
                explode: encoding.explode.unwrap_or(style == ParamStyle::Form),
                allow_reserved: encoding.allow_reserved,
                encoding_source: encoding.source.clone(),
            },
            FieldWrapperPlan {
                wrapped: false,
                content_type_literal: true,
                filename: false,
            },
            None,
        )
    } else {
        let (part_media, encoding_source) = content_field_parts(
            schema,
            encoding,
            media.oas_version,
            framing,
            position,
            projector,
        );
        let forms = if multipart {
            content_part_forms(
                part_schema(schema, position, projector),
                &part_media,
                projector,
            )
        } else {
            PartForms::Other
        };
        if let Some((text, text_scalar)) = by_value_text_media(forms, &part_media) {
            // Its sender never selects the media and never sends bytes, so it is never wrapped and carries no filename.
            (
                FieldSerializationPlan::ByValue {
                    media: ByValueMedia {
                        text: text.to_owned(),
                        json: JSON_PART_MEDIA.to_owned(),
                    },
                    encoding_source,
                },
                FieldWrapperPlan {
                    wrapped: false,
                    content_type_literal: true,
                    filename: false,
                },
                text_scalar,
            )
        } else {
            // A part whose caller names the boundary of its bytes is wrapped even under one media type, since the `contentType` carries that boundary.
            let wrapped = part_media.values.len() > 1
                || !part_media.all_concrete
                || part_media.caller_boundary.contains(&true);
            // A filename travels with an upload, so a part that admits one under some media can carry it.
            let filename = part_media.payloads.contains(&PayloadKind::Binary);
            let all_concrete = part_media.all_concrete;
            (
                FieldSerializationPlan::Content {
                    media: part_media,
                    encoding_source,
                },
                FieldWrapperPlan {
                    wrapped,
                    content_type_literal: all_concrete,
                    filename,
                },
                None,
            )
        }
    };
    // A binary upload stays the caller's bytes under a multipart media type: its schema is a string, which never nests.
    let nested = match &serialization {
        FieldSerializationPlan::Content { .. } if multipart => nested_request_parts(
            part_schema(schema, position, projector),
            encoding,
            media.oas_version,
            projector,
        ),
        FieldSerializationPlan::Content { .. }
        | FieldSerializationPlan::Style { .. }
        | FieldSerializationPlan::ByValue { .. } => None,
    };
    // A schema that constrains nothing is never typed without `null`: it is a string where every media sends text, and `unknown` otherwise.
    let text_only = serialization.content_media().is_some_and(|media| {
        media
            .payloads
            .iter()
            .all(|payload| *payload == PayloadKind::Text)
    });
    let value_type = if framing == FieldFraming::PerMedia {
        match projector.project(schema) {
            Projection::Known(Domain::FULL) if text_only => PartValueType::Text,
            Projection::Known(domain)
                if domain.contains(Domain::NULL) && domain != Domain::FULL =>
            {
                PartValueType::WithoutNull
            }
            _ => PartValueType::Schema,
        }
    } else {
        PartValueType::Schema
    };
    // A styled part is written as the text its value is, whatever `contentType` it declares.
    let writes_text = match &serialization {
        FieldSerializationPlan::Style { .. } | FieldSerializationPlan::ByValue { .. } => true,
        FieldSerializationPlan::Content { media, .. } => {
            media.payloads.contains(&PayloadKind::Text)
        }
    };
    let scalar = match &serialization {
        FieldSerializationPlan::ByValue { .. } => text_scalar,
        FieldSerializationPlan::Style { .. } | FieldSerializationPlan::Content { .. } => {
            (multipart && nested.is_none() && writes_text)
                .then(|| scalar_part_kind(part_schema(schema, position, projector), projector))
                .flatten()
        }
    };
    // A part decodes as text only where every media it admits carries text, or where it is styled.
    let decodes_text = match &serialization {
        FieldSerializationPlan::Style { .. } => true,
        FieldSerializationPlan::Content { media, .. } => text_only && !lists_json(&media.values),
        // An object, an array or `null` arrives as JSON, so it keeps its schema's `null`.
        FieldSerializationPlan::ByValue { .. } => false,
    };
    let decoded = text_part_decoded_type(
        multipart && nested.is_none() && decodes_text,
        part_schema(schema, position, projector),
        projector,
    );
    FormFieldPlan {
        name: property.name.to_owned(),
        required: property.required,
        schema: schema.clone(),
        serialization,
        wrapper,
        position,
        nested,
        value_type,
        scalar,
        decoded,
        source: meta_source(schema).clone(),
    }
}

/// Whether a part's media list names a JSON media type, under which a part's `null` parses.
fn lists_json(values: &[String]) -> bool {
    values.iter().any(|value| {
        crate::media::canonical_encoding_content_type(value)
            .is_ok_and(|parsed| is_json(&parsed.full))
    })
}

/// The type a received multipart part decodes to (`PartDecodedType`): `text` says whether it decodes as text under every media it lists, none of them JSON, and `part` is the schema of one part's value.
fn text_part_decoded_type(
    text: bool,
    part: &SchemaNode,
    projector: &PrimitiveDomainProjector<'_>,
) -> PartDecodedType {
    match projector.project(part) {
        Projection::Known(domain)
            if text && domain.contains(Domain::NULL) && domain != Domain::FULL =>
        {
            PartDecodedType::WithoutNull
        }
        _ => PartDecodedType::Schema,
    }
}

/// Which values with and without a text form a multipart part admits, the one classification the planners on both sides and the request diagnoser read: a string, a number and a boolean have a text form, while an object and an array have none (OAS 3.2 Appendix B) and the Encoding Object's default table sends them as `application/json`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PartForms {
    /// Both a value with a text form and an object or an array, such as `anyOf: [integer, object]`, with the scalar its text side carries (`ScalarPartKind`), `None` where that side admits a string.
    Mixed { text_scalar: Option<ScalarPartKind> },
    /// An object or an array, perhaps `null`, and nothing with a text form.
    StructuredOnly,
    /// Only values with a text form, perhaps `null`, or a schema that constrains nothing or that the projection cannot read.
    Other,
}

/// The forms a part's value schema admits (`PartForms`), from its projection: `part` is one part's value, an item of a repeated property.
fn part_forms(part: &SchemaNode, projector: &PrimitiveDomainProjector<'_>) -> PartForms {
    let projection = projector.project(part);
    if structured_only(projection) {
        return PartForms::StructuredOnly;
    }
    let structured = Domain::OBJECT.union(Domain::ARRAY);
    let text = Domain::STRING.union(Domain::NUMBER).union(Domain::BOOLEAN);
    match projection {
        Projection::Known(domain)
            if domain != Domain::FULL
                && domain.intersect(structured) != Domain::EMPTY
                && domain.intersect(text) != Domain::EMPTY =>
        {
            let text_side = Domain(domain.0 & !structured.0);
            PartForms::Mixed {
                text_scalar: scalar_kind_of(text_side),
            }
        }
        Projection::Known(_) | Projection::Unsupported => PartForms::Other,
    }
}

/// The forms of a part a request sends, as `part_forms` reads them, with the bytes `content_field_parts` planned for it read first: a part carried as bytes, such as an OpenAPI 3.1 typeless `enum` request part, is the caller's bytes whatever values its schema admits.
fn content_part_forms(
    part: &SchemaNode,
    media: &PartMediaPlan,
    projector: &PrimitiveDomainProjector<'_>,
) -> PartForms {
    if media.binary_upload || media.payloads.contains(&PayloadKind::Binary) {
        PartForms::Other
    } else {
        part_forms(part, projector)
    }
}

/// The text media a part admitting both a text form and an object or an array is sent under by its value, with the scalar its text carries, or `None` where its sender selects the media instead: one concrete `text/*` media type, the default `text/plain` included, takes the value's text, and an object or an array goes out as JSON beside it.
/// A list of media types and a range leave the media to the sender's choice, and a declared media type that is neither text nor JSON keeps the payload it takes.
fn by_value_text_media(
    forms: PartForms,
    media: &PartMediaPlan,
) -> Option<(&str, Option<ScalarPartKind>)> {
    let PartForms::Mixed { text_scalar } = forms else {
        return None;
    };
    match media.values.as_slice() {
        [value]
            if media.all_concrete
                && media_essence(value)
                    .to_ascii_lowercase()
                    .starts_with("text/") =>
        {
            Some((value.as_str(), text_scalar))
        }
        _ => None,
    }
}

/// The scalar a multipart part carried as text holds (`ScalarPartKind`): `part` is the schema of one part's value, an item of a repeated property, and its projection must admit a number or a boolean, perhaps `null`, and nothing else, or only null or nothing, which no text converts to.
fn scalar_part_kind(
    part: &SchemaNode,
    projector: &PrimitiveDomainProjector<'_>,
) -> Option<ScalarPartKind> {
    let Projection::Known(domain) = projector.project(part) else {
        return None;
    };
    scalar_kind_of(domain)
}

/// The scalar a text part whose value admits `domain` carries, as `scalar_part_kind` reads it.
fn scalar_kind_of(domain: Domain) -> Option<ScalarPartKind> {
    let scalars = Domain::NUMBER.union(Domain::BOOLEAN);
    if !scalars.union(Domain::NULL).contains(domain) {
        return None;
    }
    match domain.intersect(scalars) {
        Domain::NUMBER => Some(ScalarPartKind::Number),
        Domain::BOOLEAN => Some(ScalarPartKind::Boolean),
        Domain::EMPTY => Some(ScalarPartKind::Never),
        _ => Some(ScalarPartKind::NumberOrBoolean),
    }
}

/// The media type an OpenAPI 3.2 nested multipart part (§4.15.2) is framed under, as a media type of its own carrying the part's schema and its Encoding Object's nested fields, or why the part does not nest.
/// A part nests when its Encoding Object declares nested `encoding`, `prefixEncoding` or `itemEncoding` and its `contentType` is one concrete `multipart/*` media type; a list or a range leaves the nested media to the caller's choice at call time, which no one nested plan fits.
/// The nested media type is planned exactly as a request body or response media type would be, so its parts take every rule the outer ones do.
fn nested_media<'a>(
    schema: &SchemaNode,
    encoding: Option<&'a EncodingObject>,
    version: OasVersion,
) -> NestedMedia<'a> {
    let Some(encoding) =
        encoding.filter(|encoding| version >= OasVersion::V3_2 && declares_nesting(encoding))
    else {
        return NestedMedia::Plain;
    };
    let single = match encoding.content_type.as_deref() {
        Some([value]) => crate::media::canonical_encoding_content_type(value).ok(),
        _ => None,
    };
    let Some(parsed) = single.filter(|parsed| {
        parsed.range_kind == MediaRangeKind::Concrete
            && media_essence(&parsed.full).starts_with("multipart/")
    }) else {
        return NestedMedia::Ignored(encoding, NotNested::MediaChoice);
    };
    NestedMedia::Nests(
        encoding,
        Box::new(MediaType {
            essence: media_essence(&parsed.full).to_owned(),
            raw_name: parsed.full.clone(),
            full: parsed.full,
            range_kind: MediaRangeKind::Concrete,
            schema: schema.clone(),
            schema_present: true,
            examples: Vec::new(),
            encodings: encoding.encodings.clone(),
            prefix_encodings: encoding.prefix_encodings.clone(),
            item_encoding: encoding.item_encoding.clone(),
            streaming_marked: false,
            sequence: None,
            oas_version: version,
            source: encoding.source.clone(),
        }),
    )
}

/// Whether an Encoding Object declares nested `encoding`, `prefixEncoding` or `itemEncoding` (OAS 3.2 §4.15.2), the only fields through which oasts frames a part's own multipart body.
fn declares_nesting(encoding: &EncodingObject) -> bool {
    !encoding.encodings.is_empty()
        || !encoding.prefix_encodings.is_empty()
        || encoding.item_encoding.is_some()
}

/// Whether a declared media value is one concrete `multipart/*` media type.
fn concrete_multipart(value: &str) -> bool {
    crate::media::canonical_encoding_content_type(value).is_ok_and(|parsed| {
        parsed.range_kind == MediaRangeKind::Concrete
            && media_essence(&parsed.full).starts_with("multipart/")
    })
}

/// Which of an OpenAPI 3.2 multipart part's declared `contentType` values are concrete `multipart/*` media types that oasts does not frame, index-aligned with the declared list, so the part carries their bodies as bytes in both directions.
/// oasts frames a part's own multipart body only through nested fields under one concrete `multipart/*` media type (`nested_media`), so the one value of an Encoding Object declaring no nested `encoding`, `prefixEncoding` or `itemEncoding` is such a media type; so is each one in the list of a part taking a payload per media type (`FieldFraming::PerMedia`) whose schema constrains nothing, since a list never nests.
/// Empty before OpenAPI 3.2, for a part with no declared `contentType`, and for any other list.
fn unframed_multipart_media(
    schema: &SchemaNode,
    encoding: Option<&EncodingObject>,
    version: OasVersion,
    framing: FieldFraming,
    projector: &PrimitiveDomainProjector<'_>,
) -> Vec<bool> {
    let Some((encoding, declared)) = encoding
        .filter(|_| version >= OasVersion::V3_2 && framing != FieldFraming::Urlencoded)
        .and_then(|encoding| Some((encoding, encoding.content_type.as_deref()?)))
    else {
        return Vec::new();
    };
    match declared {
        [value] if !declares_nesting(encoding) => vec![concrete_multipart(value)],
        [_, _, ..]
            if framing == FieldFraming::PerMedia && unconstrained_part(schema, projector) =>
        {
            declared
                .iter()
                .map(|value| concrete_multipart(value))
                .collect()
        }
        _ => Vec::new(),
    }
}

/// Which of a multipart part's declared `contentType` values are concrete `multipart/*` media types whose body the caller frames, index-aligned with the declared list, so the caller names that body's boundary in the part's `contentType` (RFC 2046 §5.1.1 makes the boundary the one mandatory parameter of every `multipart/*` type).
/// In OpenAPI 3.2 that is every such value, by name, by position, nested and streamed, whatever the part's payload, except the one value of a part that declares nested fields and is not sent as bytes, which oasts frames (`nested_media`) or, where the nesting cannot apply, sends as declared; an upload's nesting is ignored, so its value stays the caller's bytes. Before 3.2, where oasts frames no part's own multipart body, only the values of a part sent as bytes (`binary_upload`), whose plan the mark leaves unchanged.
/// Empty for a urlencoded field and when no value is marked.
fn caller_framed_multipart_media(
    encoding: &EncodingObject,
    declared: &[String],
    version: OasVersion,
    framing: FieldFraming,
    binary_upload: bool,
) -> Vec<bool> {
    if framing == FieldFraming::Urlencoded
        || !(version >= OasVersion::V3_2 || binary_upload)
        || (declared.len() == 1 && declares_nesting(encoding) && !binary_upload)
    {
        return Vec::new();
    }
    let marked = declared
        .iter()
        .map(|value| concrete_multipart(value))
        .collect::<Vec<_>>();
    if marked.contains(&true) {
        marked
    } else {
        Vec::new()
    }
}

/// Whether every declared media of a part is carried as bytes, with at least one an unframed `multipart/*` media type (`unframed_multipart_media`): the part is then bytes as a whole, as a part declared with byte media only is.
fn unframed_multipart_bytes(
    schema: &SchemaNode,
    declared: &[String],
    unframed: &[bool],
    projector: &PrimitiveDomainProjector<'_>,
) -> bool {
    unframed.contains(&true)
        && unframed.iter().zip(declared).all(|(unframed, value)| {
            *unframed
                || (unconstrained_part(schema, projector)
                    && binary_only_media(std::slice::from_ref(value)))
        })
}

enum NestedMedia<'a> {
    /// The part declares no nesting, so it keeps its value's payload.
    Plain,
    /// The part declares nesting that cannot apply, for the reason given.
    Ignored(&'a EncodingObject, NotNested),
    /// The part nests through this Encoding Object, framed under this media type.
    Nests(&'a EncodingObject, Box<MediaType>),
}

/// Why a part whose Encoding Object declares nesting is not nested.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum NotNested {
    MediaChoice,
    BinaryUpload,
    Shape(NotPositional),
    /// Nested array-modelled `multipart/form-data` whose item at this position names no part.
    UnnamedItem(usize),
}

impl NotNested {
    fn reason(self) -> Cow<'static, str> {
        match self {
            Self::MediaChoice => Cow::Borrowed(
                "its contentType is not one concrete multipart media type, so the part is not nested",
            ),
            Self::BinaryUpload => Cow::Borrowed(
                "the part is a binary upload, so it is sent as the caller's bytes, not nested",
            ),
            Self::Shape(NotPositional::Composed) => Cow::Borrowed(
                "the value it carries is an array only through allOf, oneOf or anyOf, which nesting by position does not resolve",
            ),
            Self::Shape(_) => Cow::Borrowed(
                "the value it carries is not an array schema, so its nested parts are not ordered by position",
            ),
            Self::UnnamedItem(index) => Cow::Owned(format!(
                "item {index} of its array-modelled multipart/form-data value is not an object with exactly one property, which names the part, so the part is not nested"
            )),
        }
    }
}

/// The first slot of nested array-modelled `multipart/form-data` whose item names no part, which leaves the part not nested.
fn unnamed_form_data_item(
    slots: &PositionalSlots<'_>,
    projector: &PrimitiveDomainProjector<'_>,
) -> Option<usize> {
    slots
        .indexed()
        .find(|(_, slot)| form_data_slot(slot, projector).is_none())
        .map(|(index, _)| index)
}

/// How a request part whose Encoding Object declares nesting is split, or why it is not: by position for an array value (§4.14.5.2), and by name for an object value under `multipart/form-data` (§4.14.5.1).
/// Unlike a request body, a nested part with no array schema nests too, its parts constrained by nothing, because it has no raw bytes of its own to fall back to.
/// A nested `multipart/form-data` value whose item names no part is not nested.
fn nested_request_decision<'a>(
    schema: &SchemaNode,
    encoding: Option<&'a EncodingObject>,
    version: OasVersion,
    projector: &PrimitiveDomainProjector<'_>,
) -> Result<Option<NestedPartsPlan>, (&'a EncodingObject, NotNested)> {
    let (source, nested) = match nested_media(schema, encoding, version) {
        NestedMedia::Plain => return Ok(None),
        NestedMedia::Ignored(encoding, reason) => return Err((encoding, reason)),
        NestedMedia::Nests(encoding, nested) => (encoding, nested),
    };
    match positional_slots_of(&nested, projector, PositionalDirection::Request, true) {
        Ok(slots) => Ok(positional_parts_from(&nested, &slots, projector)
            .map(|parts| NestedPartsPlan::Positional(Box::new(parts)))),
        Err(_)
            if nested.essence == "multipart/form-data"
                && collect_form_properties(&nested.schema, projector).is_ok() =>
        {
            Ok(Some(NestedPartsPlan::Named(form_fields(
                &nested,
                FieldFraming::PerMedia,
                projector,
            ))))
        }
        Err(reason) => Err((source, NotNested::Shape(reason))),
    }
}

fn nested_request_parts(
    schema: &SchemaNode,
    encoding: Option<&EncodingObject>,
    version: OasVersion,
    projector: &PrimitiveDomainProjector<'_>,
) -> Option<NestedPartsPlan> {
    nested_request_decision(schema, encoding, version, projector)
        .ok()
        .flatten()
}

/// Plans a content-serialized form field's admitted media and payload kinds.
///
/// A field is a binary upload when its schema says so (`format: binary`, or the version's binary default), or, in a multipart body only, when its schema constrains nothing and its Encoding Object's `contentType` admits only byte media (`binary_only_part`): in every OpenAPI version that media type is then the one thing the document says about the payload.
/// Urlencoded body and querystring fields never take the second rule, because those formats are text.
/// Under `FieldFraming::PerMedia` the rule applies per admitted media type instead: a part whose schema constrains nothing and whose list mixes text and byte media takes bytes for each byte-only media type and keeps the payload of the others, so it is not a binary upload as a whole.
fn content_field_parts(
    schema: &SchemaNode,
    encoding: Option<&EncodingObject>,
    version: OasVersion,
    framing: FieldFraming,
    position: PartPosition,
    projector: &PrimitiveDomainProjector<'_>,
) -> (PartMediaPlan, Option<SourceRef>) {
    let multipart = framing != FieldFraming::Urlencoded;
    let resolved = projector.resolve_schema(schema).unwrap_or(schema);
    // Parse each declared media once, taking both facets from that single parse: the canonical
    // string and whether it is a concrete media (not a range). The default-media branch is always a
    // concrete literal, so it needs no parse.
    let (values, all_concrete, binary_upload, declared, byte_arms, caller_boundary) = match encoding
        .and_then(|encoding| encoding.content_type.as_ref())
    {
        None => {
            let (media, binary) =
                default_part_media(schema, version, position, projector, &mut HashSet::new());
            (
                vec![media.to_owned()],
                true,
                binary,
                false,
                Vec::new(),
                Vec::new(),
            )
        }
        Some(values) => {
            let mut canonicals = Vec::with_capacity(values.len());
            let mut all_concrete = true;
            let mut any_multipart = false;
            for value in values {
                match crate::media::canonical_encoding_content_type(value) {
                    Ok(parsed) => {
                        all_concrete &= parsed.range_kind == MediaRangeKind::Concrete;
                        any_multipart |= parsed.range_kind == MediaRangeKind::Concrete
                            && media_essence(&parsed.full).starts_with("multipart/");
                        canonicals.push(parsed.full);
                    }
                    Err(()) => {
                        all_concrete = false;
                        canonicals.push(value.clone());
                    }
                }
            }
            let part = part_schema(schema, position, projector);
            let unframed = unframed_multipart_media(part, encoding, version, framing, projector);
            let binary_upload = explicit_binary_upload(
                schema,
                position,
                projector,
                &mut HashSet::new(),
                &mut HashSet::new(),
            ) || (multipart && binary_only_part(part, values, projector))
                || unframed_multipart_bytes(part, values, &unframed, projector);
            let byte_arms = if framing == FieldFraming::PerMedia
                && !binary_upload
                && unconstrained_part(part, projector)
            {
                values
                    .iter()
                    .enumerate()
                    .map(|(index, value)| {
                        unframed.get(index).copied().unwrap_or(false)
                            || binary_only_media(std::slice::from_ref(value))
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let caller_boundary = match encoding {
                Some(encoding) if any_multipart => {
                    caller_framed_multipart_media(encoding, values, version, framing, binary_upload)
                }
                _ => Vec::new(),
            };
            (
                canonicals,
                all_concrete,
                binary_upload,
                true,
                byte_arms,
                caller_boundary,
            )
        }
    };
    // A binary upload is binary for every admitted media, independent of the media string, so it
    // short-circuits the per-value classification (which is only ever reached with `binary_upload`
    // false). Each value gets a fresh cycle-guard set — a cycle is per-traversal.
    let payloads = if binary_upload {
        vec![PayloadKind::Binary; values.len()]
    } else {
        values
            .iter()
            .enumerate()
            .map(|(index, value)| {
                if byte_arms.get(index).copied().unwrap_or(false) {
                    PayloadKind::Binary
                } else {
                    content_payload_kind(resolved, value, position, projector, &mut HashSet::new())
                }
            })
            .collect()
    };
    (
        PartMediaPlan {
            values,
            payloads,
            all_concrete,
            binary_upload,
            declared,
            caller_boundary,
        },
        encoding.map(|encoding| encoding.source.clone()),
    )
}

/// Whether a part schema declares `format: binary`, through `$ref` chains, a lowered conjunction's branches and, by name, an array's `items`.
/// The caller seeds `visited` and `path`; a ref-cyclic array, or a branch referring back to a schema the walk is inside (`PrimitiveDomainProjector::walk_resolved`), is not an upload.
fn explicit_binary_upload(
    schema: &SchemaNode,
    position: PartPosition,
    projector: &PrimitiveDomainProjector<'_>,
    visited: &mut HashSet<(String, String)>,
    path: &mut HashSet<usize>,
) -> bool {
    projector.walk_resolved(schema, path, std::convert::identity, |resolved, path| {
        explicit_binary_upload_of(
            resolved.unwrap_or(schema),
            position,
            projector,
            visited,
            path,
        )
    })
}

fn explicit_binary_upload_of(
    resolved: &SchemaNode,
    position: PartPosition,
    projector: &PrimitiveDomainProjector<'_>,
    visited: &mut HashSet<(String, String)>,
    path: &mut HashSet<usize>,
) -> bool {
    match resolved {
        SchemaNode::Primitive {
            ty: PrimitiveType::String,
            format: Some(format),
            ..
        } => format == "binary",
        // By name an array of uploads is one upload per part; by position the array is one part's whole value.
        SchemaNode::Array { items, .. }
            if position == PartPosition::ByName && enter_array_items(items, visited) =>
        {
            explicit_binary_upload(items, position, projector, visited, path)
        }
        SchemaNode::AllOf { branches, .. } => branches
            .iter()
            .any(|branch| explicit_binary_upload(branch, position, projector, visited, path)),
        SchemaNode::Ref { .. }
        | SchemaNode::Primitive { .. }
        | SchemaNode::Finite { .. }
        | SchemaNode::Object { .. }
        | SchemaNode::Array { .. }
        | SchemaNode::Tuple { .. }
        | SchemaNode::OneOf { .. }
        | SchemaNode::AnyOf { .. }
        | SchemaNode::Any { .. }
        | SchemaNode::Never { .. }
        | SchemaNode::Unknown { .. } => false,
    }
}

/// The schema one part of a multipart field carries: by name an array property is sent as one part per item (OAS 3.2 §4.14.5.1), so its `items`, one level deep, and otherwise, and always by position, the schema itself.
fn part_schema<'a>(
    schema: &'a SchemaNode,
    position: PartPosition,
    projector: &'a PrimitiveDomainProjector<'_>,
) -> &'a SchemaNode {
    match projector.resolve_schema(schema).unwrap_or(schema) {
        SchemaNode::Array { items, .. } if position == PartPosition::ByName => items,
        _ => schema,
    }
}

/// Whether an unconstrained multipart part is carried as bytes because of its declared media alone: its schema is known to admit every JSON type, it has no `contentEncoding` or typeless `format: byte` (an encoded string stays text), and every media type its `contentType` admits is binary-only (`binary_only_media`).
/// A schema the projection cannot read, such as one with a branch lowered to `unknown`, is not known to be unconstrained, so it keeps its value type.
fn binary_only_part(
    schema: &SchemaNode,
    declared: &[String],
    projector: &PrimitiveDomainProjector<'_>,
) -> bool {
    unconstrained_part(schema, projector) && binary_only_media(declared)
}

/// The schema half of `binary_only_part`: the part schema is known to admit every JSON type and has no `contentEncoding` or typeless `format: byte`, so its declared media alone say what the part carries.
fn unconstrained_part(schema: &SchemaNode, projector: &PrimitiveDomainProjector<'_>) -> bool {
    let resolved = projector.resolve_schema(schema).unwrap_or(schema);
    projector.project(resolved) == Projection::Known(Domain::FULL)
        && resolved_content_encoding(schema, projector, &mut HashSet::new()).is_none()
        && !resolved_byte_format(schema, projector, &mut HashSet::new())
}

/// Whether every media type in an Encoding Object's `contentType` list carries bytes rather than a string: none is JSON, a JSON text sequence (`application/jsonl`, `application/x-ndjson`, `application/json-seq`, `+json-seq`), `text/*`, XML, YAML (`application/yaml`, `application/x-yaml`, `+yaml`), another textual application type (`application/javascript`, `application/ecmascript`, `application/sql`, `application/graphql`, `application/toml`, `application/xml-dtd`), `application/x-www-form-urlencoded`, `message/*` or `multipart/*`.
/// A range is judged by what it can match, so `image/*` is binary-only while `application/*` and `*/*` are not; a malformed value says nothing certain and is not binary-only.
pub(crate) fn binary_only_media(declared: &[String]) -> bool {
    !declared.is_empty()
        && declared.iter().all(|value| {
            crate::media::canonical_encoding_content_type(value).is_ok_and(|parsed| {
                let essence = media_essence(&parsed.full);
                let (ty, subtype) = essence.split_once('/').unwrap_or((essence, ""));
                if subtype == "*" {
                    return !matches!(ty, "*" | "application" | "text" | "multipart" | "message");
                }
                !(ty == "text"
                    || ty == "multipart"
                    || ty == "message"
                    || is_json(essence)
                    || crate::media::is_xml(essence)
                    || matches!(
                        essence,
                        "application/yaml"
                            | "application/x-yaml"
                            | "application/jsonl"
                            | "application/x-ndjson"
                            | "application/json-seq"
                            | "application/javascript"
                            | "application/ecmascript"
                            | "application/sql"
                            | "application/graphql"
                            | "application/toml"
                            | "application/xml-dtd"
                    )
                    || subtype.ends_with("+yaml")
                    || subtype.ends_with("+json-seq")
                    || essence == "application/x-www-form-urlencoded")
            })
        })
}

/// Whether a part schema declares the typeless `format: byte`, resolved through `$ref` chains and a lowered conjunction's branches as `resolved_content_encoding` resolves its annotation.
/// The caller seeds `path` (`PrimitiveDomainProjector::walk_resolved`); a branch referring back to a schema the walk is inside counts as an unresolvable ref.
fn resolved_byte_format(
    schema: &SchemaNode,
    projector: &PrimitiveDomainProjector<'_>,
    path: &mut HashSet<usize>,
) -> bool {
    projector.walk_resolved(schema, path, std::convert::identity, |resolved, path| {
        let resolved = resolved.unwrap_or(schema);
        resolved.meta().byte_format
            || matches!(resolved, SchemaNode::AllOf { branches, .. } if branches.iter().any(|branch| resolved_byte_format(branch, projector, path)))
    })
}

/// The `contentEncoding` in effect for a part schema, resolved through `$ref` chains and the
/// branches of a lowered conjunction. `SchemaMeta::split_for_conjunction` moves the annotation onto
/// the synthetic typed branch, so a `{$ref, contentEncoding}` part carries it on a sibling of the
/// shape branch; this reunites them the way the classifier folds a conjunction's shape.
/// The caller seeds `path` (`PrimitiveDomainProjector::walk_resolved`); a branch referring back to a schema the walk is inside counts as an unresolvable ref.
fn resolved_content_encoding<'a>(
    schema: &'a SchemaNode,
    projector: &'a PrimitiveDomainProjector<'_>,
    path: &mut HashSet<usize>,
) -> Option<&'a str> {
    projector.walk_resolved(schema, path, std::convert::identity, |resolved, path| {
        let resolved = resolved.unwrap_or(schema);
        if let Some(encoding) = resolved.meta().content_encoding.as_deref() {
            return Some(encoding);
        }
        match resolved {
            SchemaNode::AllOf { branches, .. } => branches
                .iter()
                .find_map(|branch| resolved_content_encoding(branch, projector, path)),
            _ => None,
        }
    })
}

// The media component is always a static literal, so it is returned borrowed: `diagnose_form_media`
// reads only the binary-upload bool (no allocation on that path), while `content_field_parts`
// `.to_owned()`s the media exactly where it stores it. The caller seeds `visited`; a ref-cyclic
// array bottoms out at the text/plain fallback rather than overflowing the stack.
fn default_part_media(
    schema: &SchemaNode,
    version: OasVersion,
    position: PartPosition,
    projector: &PrimitiveDomainProjector<'_>,
    visited: &mut HashSet<(String, String)>,
) -> (&'static str, bool) {
    let encoding = resolved_content_encoding(schema, projector, &mut HashSet::new());
    // A positional part's value is already one item of the body array, as an item of a by-name array property is.
    let nested = position == PartPosition::ByPosition;
    default_part_media_impl(
        schema,
        version,
        encoding,
        nested,
        projector,
        visited,
        &mut HashSet::new(),
    )
}

// `encoding` is the part's effective `contentEncoding`, resolved once through `$ref`/conjunction branches so it reaches the shape branch even when `split_for_conjunction` moved it to a sibling.
// `nested` says the schema is already an array's item: the value one part carries.
// `path` holds the ref targets the conjunction walk is inside, each with the `nested` and `encoding` it was entered under (`PrimitiveDomainProjector::walk_resolved`); a branch referring back to one of them under the same two counts as an unresolvable ref.
fn default_part_media_impl<'e>(
    schema: &'e SchemaNode,
    version: OasVersion,
    encoding: Option<&'e str>,
    nested: bool,
    projector: &'e PrimitiveDomainProjector<'_>,
    visited: &mut HashSet<(String, String)>,
    path: &mut HashSet<PartMediaWalk<'e>>,
) -> (&'static str, bool) {
    projector.walk_resolved(
        schema,
        path,
        |index| (index, nested, encoding),
        |resolved, path| {
            let resolved = resolved.unwrap_or(schema);
            default_part_media_of(
                resolved, version, encoding, nested, projector, visited, path,
            )
        },
    )
}

/// A ref target the default part media walk is inside, with the `nested` and `encoding` it was entered under: re-entering it under both again repeats the walk exactly, while re-entering it under either changed can still end, as an array inside a part does at the OAS 3.2 `array` row.
type PartMediaWalk<'e> = (usize, bool, Option<&'e str>);

/// The `path` a walk takes below an array's `items` that `enter_array_items` admitted: a `$ref` item is now in `visited`, which bounds every cycle through it, so the walk below it starts afresh in `fresh` and may re-enter the ref targets above it, until `visited` refuses the item again; an inline item keeps `path`, so a cycle that returns through a conjunction branch rather than a `$ref` item is still cut.
fn below_items<'p, K>(
    items: &SchemaNode,
    path: &'p mut HashSet<K>,
    fresh: &'p mut HashSet<K>,
) -> &'p mut HashSet<K> {
    if matches!(items, SchemaNode::Ref { .. }) {
        fresh
    } else {
        path
    }
}

fn default_part_media_of<'e>(
    resolved: &'e SchemaNode,
    version: OasVersion,
    encoding: Option<&'e str>,
    nested: bool,
    projector: &'e PrimitiveDomainProjector<'_>,
    visited: &mut HashSet<(String, String)>,
    path: &mut HashSet<PartMediaWalk<'e>>,
) -> (&'static str, bool) {
    match resolved {
        SchemaNode::Ref { .. } => ("application/octet-stream", false),
        SchemaNode::Primitive {
            ty: PrimitiveType::String,
            format,
            ..
        } if format.as_deref() == Some("binary") => ("application/octet-stream", true),
        SchemaNode::Primitive {
            ty: PrimitiveType::String,
            ..
        } if version >= OasVersion::V3_1 && encoding.is_some() => {
            ("application/octet-stream", false)
        }
        SchemaNode::Primitive {
            ty: PrimitiveType::String,
            format,
            ..
        } if version == OasVersion::V3_0 && format.as_deref() == Some("byte") => {
            ("application/octet-stream", false)
        }
        SchemaNode::Object { .. } | SchemaNode::Tuple { .. } => ("application/json", false),
        // OAS 3.2 §4.15.1.1: a top-level array's parts each carry one item, so only an array inside that item meets the table's `array` row, which defaults to JSON. Earlier versions give no such row and keep classifying by the innermost items.
        SchemaNode::Array { .. } if nested && version >= OasVersion::V3_2 => {
            ("application/json", false)
        }
        SchemaNode::Array { items, .. } if enter_array_items(items, visited) => {
            // An array's items carry their own encoding, not the array-level one.
            let items_encoding = resolved_content_encoding(items, projector, &mut HashSet::new());
            default_part_media_impl(
                items,
                version,
                items_encoding,
                true,
                projector,
                visited,
                below_items(items, path, &mut HashSet::new()),
            )
        }
        SchemaNode::Array { .. } => ("text/plain", false),
        SchemaNode::Any { .. } | SchemaNode::Finite { .. } if version >= OasVersion::V3_1 => {
            // Mirror the `Primitive{String}` arm above: a schemaless 3.1 field carrying
            // `contentEncoding` transmits the already-encoded string on the wire (OAS 3.1.1), so it
            // is not a binary upload. Without the annotation the schemaless default stays binary.
            ("application/octet-stream", encoding.is_none())
        }
        SchemaNode::AllOf { branches, .. } if version >= OasVersion::V3_1 && encoding.is_some() => {
            // A lowered conjunction (`SchemaMeta::split_for_conjunction`) scatters the original
            // schema's shape and its `contentEncoding` across sibling branches. Classify through
            // them with the reunited `encoding` so a `{$ref, contentEncoding}` part matches the
            // un-lowered `{type, contentEncoding}` spelling; a branch's text/plain is the "no
            // opinion" fallback, so the first branch with a concrete media wins.
            branches
                .iter()
                .map(|branch| {
                    default_part_media_impl(
                        branch, version, encoding, nested, projector, visited, path,
                    )
                })
                .find(|(media, _)| *media != "text/plain")
                .unwrap_or(("text/plain", false))
        }
        // A value that is only ever an object or an array, perhaps null, has no text form, so it takes the table's `object` row, as a `oneOf` of an object and null or an `anyOf` of an object and an array does.
        _ if structured_only(projector.project(resolved)) => ("application/json", false),
        _ => ("text/plain", false),
    }
}

/// Whether a projected part value admits an object or an array and nothing with a text form, a string, a number or a boolean, beside perhaps `null`.
fn structured_only(projection: Projection) -> bool {
    let structured = Domain::OBJECT.union(Domain::ARRAY);
    matches!(projection, Projection::Known(domain)
        if domain.intersect(structured) != Domain::EMPTY
            && structured.union(Domain::NULL).contains(domain))
}

/// Plans how each property of a `multipart/form-data` response object decodes.
///
/// The declared object's `properties` become the named parts and its `additionalProperties` becomes the rule for a part naming none of them. A schema that is not object-shaped at all (an absent `schema` keyword, `type: string`, a broken `$ref`) declares no property to map onto, so every part falls to the open fallback and the emitted type is a bare index signature.
///
/// `encodings` are the Media Type Object's Encoding Objects, which OpenAPI 3.2 extends to responses (parse leaves them empty for an earlier document).
/// A part's declared `contentType` replaces the schema-derived decoding wherever decoding by it still yields a value the schema admits, and a `text/*` value refused for that reason is reported (`declared_response_payload`).
/// Only named properties can carry one: an Encoding Object is keyed by property name, and an `additionalProperties` part has none.
/// The Encoding Object's `headers` describe part headers the decoder never surfaces, and its RFC 6570 fields apply to urlencoded bodies, which the response decoder reads as text, so neither changes how a part decodes.
fn multipart_response_plan(
    schema: &SchemaNode,
    encodings: &[(String, EncodingObject)],
    version: OasVersion,
    framing: FieldFraming,
    projector: &PrimitiveDomainProjector<'_>,
    sink: &mut DiagnosticSink,
) -> NamedMultipartResponsePlan {
    // Nothing constrains the part, so the property renders as `unknown` and the wire classifies it.
    // The node is synthesized rather than borrowed from the object: the object's own schema would
    // render as the whole decoded type, which is not what an undeclared part carries.
    let open_fallback = |schema: &SchemaNode| MultipartResponseShape {
        payload: MultipartResponsePayload::Wire,
        repeated: false,
        schema: SchemaNode::Any {
            meta: SchemaNode::meta(schema).clone(),
        },
        nested: None,
        selected: Vec::new(),
        scalar: None,
        decoded: PartDecodedType::Schema,
    };
    let Some(SchemaNode::Object {
        properties,
        additional_properties,
        ..
    }) = projector.resolve_schema(schema)
    else {
        return NamedMultipartResponsePlan {
            parts: Vec::new(),
            additional: open_fallback(schema),
            open: true,
        };
    };
    let encodings_by_name: HashMap<&str, &EncodingObject> = encodings
        .iter()
        .map(|(name, encoding)| (name.as_str(), encoding))
        .collect();
    let parts = properties
        .iter()
        .map(|(name, property, meta)| {
            // As on the request side, an RFC 6570 field on a multipart Encoding Object means its `contentType` is ignored (OAS 3.2 §4.15.1.2).
            let encoding = encodings_by_name
                .get(name.as_str())
                .copied()
                .filter(|encoding| !encoding.has_rfc6570_fields());
            let (shape, refused) = multipart_response_shape(
                property,
                encoding,
                version,
                (PartPosition::ByName, framing),
                projector,
                &format!("'{name}'"),
                sink,
            );
            if let (Some(encoding), Some(refused)) = (encoding, refused) {
                sink.push(source_diagnostic(
                    CODE_RESPONSE_PART_CONTENT_TYPE_IGNORED,
                    format!(
                        "multipart response part '{name}' declares contentType {refused:?}, but its schema admits no string, so the part decodes as {} instead",
                        shape.payload.as_str()
                    ),
                    &encoding.source,
                    Severity::Warning,
                ));
            }
            MultipartResponsePartPlan {
                name: name.clone(),
                required: meta.required,
                shape,
            }
        })
        .collect();
    let (additional, open) = match additional_properties {
        AdditionalProperties::Schema(additional)
        | AdditionalProperties::Allowed(Some(additional)) => (
            multipart_response_shape(
                additional,
                None,
                version,
                (PartPosition::ByName, framing),
                projector,
                "",
                sink,
            )
            .0,
            true,
        ),
        AdditionalProperties::Allowed(None) => (open_fallback(schema), true),
        // A closed schema still decodes an unexpected part rather than dropping it — the same thing
        // `JSON.parse` does with an undeclared member — so the fallback shape survives; only the
        // emitted index signature goes away.
        AdditionalProperties::Forbidden => (open_fallback(schema), false),
    };
    NamedMultipartResponsePlan {
        parts,
        additional,
        open,
    }
}

/// Plans the slots of an OpenAPI 3.2 multipart response decoded by position, or `None` when it is not.
///
/// A slot's declared `contentType` comes from its Encoding Object, `prefixEncoding[i]` or `itemEncoding`, and replaces the schema-derived decoding where `declared_response_payload` lets it, with OASTS5114 for a refused `text/*` value, reported once per Encoding Object.
/// A slot of array-modelled `multipart/form-data` decodes its item's single property, ignoring the `contentType` of an Encoding Object whose RFC 6570 fields make it ignored, and surfaces no part header (RFC 7578 §4.8).
/// A slot of any other multipart media type surfaces the part headers its Encoding Object declares and a request part could send (`part_headers`).
fn positional_response_plan(
    media: &MediaType,
    status: &str,
    projector: &PrimitiveDomainProjector<'_>,
    sink: &mut DiagnosticSink,
) -> Option<PositionalResponsePlan> {
    let slots = positional_decision(media, projector, PositionalDirection::Response)?.ok()?;
    positional_response_from(
        media,
        &slots,
        ResponseScope::Body { status },
        projector,
        sink,
    )
}

/// Where a multipart response decoded by position sits, which its diagnostics name it by.
#[derive(Clone, Copy, Debug)]
enum ResponseScope<'a> {
    /// The body of the response keyed `status`.
    Body { status: &'a str },
    /// The nested body of part `label` (§4.15.2), whose Encoding Object is `source`.
    Nested {
        label: &'a str,
        source: &'a SourceRef,
    },
}

impl MultipartResponseShape {
    /// Whether the part decodes as text that no text converts to (`ScalarPartKind::Never`), so the client fails every part it receives here.
    fn never_decodes(&self) -> bool {
        self.payload == MultipartResponsePayload::Text && self.scalar == Some(ScalarPartKind::Never)
    }

    /// What the part admits on the side that decodes it: a part decoded as text admitting only null never decodes, a JSON one decodes `null`, and a nested part's value is checked at its own nested level.
    fn received_admits(&self, projector: &PrimitiveDomainProjector<'_>) -> PartAdmits {
        if self.nested.is_some() {
            return PartAdmits::Value;
        }
        match projected_admits(&self.schema, projector) {
            PartAdmits::OnlyNull(bound) if self.never_decodes() => PartAdmits::OnlyNull(bound),
            PartAdmits::Nothing => PartAdmits::Nothing,
            PartAdmits::OnlyNull(_) | PartAdmits::Value => PartAdmits::Value,
        }
    }
}

/// Why a part decoded as text never carries null.
const TEXT_NEVER_DECODES: &str = "a text part never decodes to";

/// Warns on a multipart response decoded by position, or a nested body of one, whose schema no body the client can decode satisfies (OASTS5209): the client validates no multipart response, so such a response fails to decode or resolves with parts its schema refuses.
fn diagnose_response_inhabitance(
    media: &MediaType,
    plan: &PositionalResponsePlan,
    scope: ResponseScope<'_>,
    projector: &PrimitiveDomainProjector<'_>,
    sink: &mut DiagnosticSink,
) {
    let received = |part: &PositionalResponsePart| SlotFact {
        admits: part.shape.received_admits(projector),
        checked: true,
        caller_named: false,
    };
    let prefix = plan.prefix.iter().map(received).collect::<Vec<_>>();
    let counts = positional_counts(media, plan.required, projector);
    let body = match scope {
        ResponseScope::Body { .. } => "body",
        ResponseScope::Nested { .. } => "nested body",
    };
    let with_part = |reason: NeedReason| {
        if reason == NeedReason::OnePart {
            " with a part"
        } else {
            ""
        }
    };
    // A body of no part decodes to an empty array, which satisfies a schema whose only minimum is RFC 2046's one part, so those warnings speak of the bodies that carry a part.
    let (unsatisfied, any_part) = match positional_inhabitance(
        counts,
        &prefix,
        plan.rest.as_ref().map(received),
    ) {
        Inhabitance::Inhabited => return,
        Inhabitance::NoPart => ("its schema admits no part".to_owned(), true),
        Inhabitance::Dead {
            index, part, needs, ..
        } => (
            format!(
                "no {body}{} the client can decode satisfies its schema: {}, and every {body} needs part {index} ({})",
                with_part(needs.reason),
                part.text(index, TEXT_NEVER_DECODES),
                needs.reason.text()
            ),
            needs.reason == NeedReason::OnePart,
        ),
        Inhabitance::Refused(refusal) => (
            format!(
                "no {body}{} the client can decode satisfies its schema: {}",
                with_part(refusal.needs().reason),
                refusal.text()
            ),
            refusal.needs().reason == NeedReason::OnePart,
        ),
    };
    let unsatisfied = format!(
        "is decoded by position but {unsatisfied}, and the client validates no multipart response"
    );
    match scope {
        ResponseScope::Body { status } => sink.push(source_diagnostic(
            CODE_RESPONSE_BODY_UNSATISFIABLE,
            format!(
                "response '{status}' media '{}' {unsatisfied}, so every response under this media{} fails with outcome \"response-decode\" or resolves with parts its schema refuses",
                media.full,
                if any_part { " that carries a part" } else { "" }
            ),
            &media.source,
            Severity::Warning,
        )),
        ResponseScope::Nested { label, source } => push_once(
            sink,
            source_diagnostic(
                CODE_RESPONSE_BODY_UNSATISFIABLE,
                format!(
                    "the nested '{}' body of multipart response part {label} {unsatisfied}, so every response {} fails with outcome \"response-decode\" or resolves with a nested body its schema refuses",
                    media.full,
                    if any_part {
                        format!("whose part {label} carries a nested part")
                    } else {
                        format!("that carries part {label}")
                    }
                ),
                source,
                Severity::Warning,
            ),
        ),
    }
}

fn positional_response_from(
    media: &MediaType,
    slots: &PositionalSlots<'_>,
    scope: ResponseScope<'_>,
    projector: &PrimitiveDomainProjector<'_>,
    sink: &mut DiagnosticSink,
) -> Option<PositionalResponsePlan> {
    let mut reported: Vec<SourceRef> = Vec::new();
    let required = slots.prefix.iter().filter(|slot| slot.required).count();
    let opens_rest = slots.rest.is_some();
    // The rest slot comes last, at the first position past the prefix.
    slots
        .indexed()
        .map(|(index, slot)| {
            positional_response_part(
                media,
                slot,
                &index.to_string(),
                projector,
                &mut reported,
                sink,
            )
        })
        .collect::<Option<Vec<_>>>()
        .map(|mut prefix| {
            let rest = if opens_rest { prefix.pop() } else { None };
            let plan = PositionalResponsePlan {
                prefix,
                closed: rest.is_none(),
                rest,
                required,
            };
            diagnose_response_inhabitance(media, &plan, scope, projector, sink);
            plan
        })
}

/// Plans one slot of a multipart response decoded by position or streamed, or `None` when it is a slot of `multipart/form-data` whose item schema names no part.
/// `label` names the part in its diagnostics, and `reported` holds the Encoding Objects whose refused `contentType` was already reported, since one can describe several slots.
fn positional_response_part(
    media: &MediaType,
    slot: &PositionalSlot<'_>,
    label: &str,
    projector: &PrimitiveDomainProjector<'_>,
    reported: &mut Vec<SourceRef>,
    sink: &mut DiagnosticSink,
) -> Option<PositionalResponsePart> {
    let (naming, value, encoding, headers) = if media.essence == "multipart/form-data" {
        let named = form_data_slot(slot, projector)?;
        let naming = match named.naming {
            FormDataSlotNaming::Named(name) => PartNaming::Named(name.to_owned()),
            FormDataSlotNaming::Caller => PartNaming::Caller,
        };
        let encoding = slot
            .encoding
            .filter(|encoding| !encoding.has_rfc6570_fields());
        (naming, named.value, encoding, Vec::new())
    } else {
        let headers = part_headers(slot.encoding, projector).sent;
        (
            PartNaming::Unnamed,
            slot.schema.clone(),
            slot.encoding,
            headers,
        )
    };
    let (shape, refused) = multipart_response_shape(
        &value,
        encoding,
        media.oas_version,
        (PartPosition::ByPosition, FieldFraming::PerMedia),
        projector,
        label,
        sink,
    );
    if let (Some(encoding), Some(refused)) = (encoding, refused)
        && !reported.contains(&encoding.source)
    {
        reported.push(encoding.source.clone());
        sink.push(source_diagnostic(
            CODE_RESPONSE_PART_CONTENT_TYPE_IGNORED,
            format!(
                "multipart response part {label} declares contentType {refused:?}, but its schema admits no string, so the part decodes as {} instead",
                shape.payload.as_str()
            ),
            &encoding.source,
            Severity::Warning,
        ));
    }
    Some(PositionalResponsePart {
        naming,
        shape,
        headers,
    })
}

/// Plans an OpenAPI 3.2 multipart response streamed by its `itemSchema`, or `None` when it is not one or when its item names no part of `multipart/form-data` (OASTS5202).
/// The single slot is planned as the rest slot of a response decoded by position, and a part body may hold `maxLength` bytes when the part is carried as bytes (§4.14.3.2), whatever it declares, or else `MULTIPART_STREAM_PART_LIMIT`.
fn stream_response_plan(
    media: &MediaType,
    status: &str,
    projector: &PrimitiveDomainProjector<'_>,
    sink: &mut DiagnosticSink,
) -> Option<MultipartResponsePlan> {
    let slot = stream_slot(media)?;
    let mut item = DiagnosticSink::new();
    let part = positional_response_part(
        media,
        &slot,
        STREAM_PART_LABEL,
        projector,
        &mut Vec::new(),
        &mut item,
    );
    sink.extend(without_nested_inhabitance(item));
    let part = part?;
    // A stream is never checked by count, and a part decoded as JSON or bytes still decodes whatever its schema admits, so only a part no text converts to fails every part.
    let fact = SlotFact {
        admits: if part.shape.never_decodes() {
            part.shape.received_admits(projector)
        } else {
            PartAdmits::Value
        },
        checked: true,
        caller_named: false,
    };
    let subject = match positional_inhabitance(PositionalCounts::STREAM, &[], Some(fact)) {
        Inhabitance::Dead { part: dead, .. } => {
            Some(dead_stream_part(&part.naming, dead, TEXT_NEVER_DECODES))
        }
        Inhabitance::Refused(_) => Some(match &part.naming {
            PartNaming::Named(name) => format!("the part '{name}' its items carry admits no value"),
            PartNaming::Unnamed | PartNaming::Caller => {
                "its item schema admits no value".to_owned()
            }
        }),
        Inhabitance::Inhabited | Inhabitance::NoPart => None,
    };
    if let Some(subject) = subject {
        sink.push(source_diagnostic(
            CODE_RESPONSE_BODY_UNSATISFIABLE,
            format!(
                "response '{status}' media '{}' streams its parts by itemSchema but {subject}, so every part a response streams under this media fails decoding and ends the iteration with a SequenceStreamFailure",
                media.full
            ),
            &media.source,
            Severity::Warning,
        ));
    }
    let limit = stream_part_limit(&part.shape, projector);
    let checked = projector.multipart_item_checked(media);
    let converts = checked
        && stream_part_media(media, projector)
            .is_some_and(|admitted| decodes_as_written(&part.shape, &admitted));
    Some(MultipartResponsePlan::Stream {
        slot: Box::new(part),
        limit,
        checked,
        converts,
    })
}

/// The bytes one streamed part body may hold: the `maxLength` of a value carried as bytes, which counts octets there (§4.14.3.2), and otherwise `MULTIPART_STREAM_PART_LIMIT`.
/// A part decoded by the media it arrives under may be text, whose `maxLength` counts characters rather than bytes, so it keeps the default.
/// A nested part carries an array, which never decodes to bytes, so it keeps the default as well.
fn stream_part_limit(
    shape: &MultipartResponseShape,
    projector: &PrimitiveDomainProjector<'_>,
) -> u64 {
    if shape.payload != MultipartResponsePayload::Binary {
        return MULTIPART_STREAM_PART_LIMIT;
    }
    byte_part_limit(&shape.schema, projector)
}

/// The bytes one part body of a streamed request may hold, by `stream_part_limit`'s rule: the `maxLength` of a part every admitted media carries as bytes, and otherwise `MULTIPART_STREAM_PART_LIMIT`.
fn stream_request_part_limit(
    part: &PositionalPartPlan,
    projector: &PrimitiveDomainProjector<'_>,
) -> u64 {
    if !part.value.is_binary_upload() {
        return MULTIPART_STREAM_PART_LIMIT;
    }
    byte_part_limit(&part.value.schema, projector)
}

/// The `maxLength` of a part carried as bytes, which counts octets there (§4.14.3.2), or `MULTIPART_STREAM_PART_LIMIT` when it declares none.
/// Every `allOf` branch applies to the value, so the smallest `maxLength` among them bounds it, and a declared one above the default still overrides it.
fn byte_part_limit(schema: &SchemaNode, projector: &PrimitiveDomainProjector<'_>) -> u64 {
    smallest_max_length(schema, projector, &mut HashSet::new())
        .unwrap_or(MULTIPART_STREAM_PART_LIMIT)
}

/// The smallest `maxLength` declared on `schema` or on any branch of its `allOf`s at any depth, through `$ref` chains, or `None` when none declares one.
/// `path` holds the ref targets the walk is inside (`PrimitiveDomainProjector::walk_resolved`), so a branch referring back to one of them adds nothing.
fn smallest_max_length(
    schema: &SchemaNode,
    projector: &PrimitiveDomainProjector<'_>,
    path: &mut HashSet<usize>,
) -> Option<u64> {
    projector.walk_resolved(schema, path, std::convert::identity, |resolved, path| {
        let resolved = resolved.unwrap_or(schema);
        let own = SchemaNode::meta(resolved).string_constraints().max_length;
        let SchemaNode::AllOf { branches, .. } = resolved else {
            return own;
        };
        branches
            .iter()
            .filter_map(|branch| smallest_max_length(branch, projector, path))
            .chain(own)
            .min()
    })
}

/// `label` names the part in a diagnostic about its nesting: its quoted name, or its index for a part decoded by position.
/// `part` says how the part relates to its value and how it is framed: under `FieldFraming::PerMedia`, a part that constrains nothing and whose declared media mix text and byte media decodes by the media it arrives under (`per_media_response_payloads`).
fn multipart_response_shape(
    schema: &SchemaNode,
    encoding: Option<&EncodingObject>,
    version: OasVersion,
    part: (PartPosition, FieldFraming),
    projector: &PrimitiveDomainProjector<'_>,
    label: &str,
    sink: &mut DiagnosticSink,
) -> (MultipartResponseShape, Option<String>) {
    let (position, framing) = part;
    let declared = encoding.and_then(|encoding| encoding.content_type.as_deref());
    let mut visited = HashSet::new();
    let resolved = projector.resolve_schema(schema).unwrap_or(schema);
    let by_name = position == PartPosition::ByName;
    let repeated = by_name && matches!(resolved, SchemaNode::Array { .. });
    let derived = multipart_response_payload(schema, version, !by_name, projector, &mut visited);
    let part = part_schema(schema, position, projector);
    let unframed = unframed_multipart_media(part, encoding, version, framing, projector);
    report_unframed_multipart(encoding, &unframed, label, sink);
    let whole_bytes = declared
        .is_some_and(|declared| unframed_multipart_bytes(part, declared, &unframed, projector));
    let forms = part_forms(part, projector);
    let selected = match (by_value_response_media(forms, declared), declared) {
        (Some(selected), _) if !whole_bytes => selected,
        (_, Some(declared)) if !whole_bytes => {
            per_media_response_payloads(part, declared, (position, framing), &unframed, projector)
        }
        _ => Vec::new(),
    };
    let (payload, refused) = if whole_bytes {
        (MultipartResponsePayload::Binary, None)
    } else if selected.is_empty() {
        declared.map_or((derived, None), |declared| {
            declared_response_payload(resolved, declared, derived, position, projector)
        })
    } else {
        (MultipartResponsePayload::Selected, None)
    };
    // Before OpenAPI 3.2 a response part is the server's framed bytes only where it decodes as bytes, as an upload does on the request side.
    report_caller_framed_boundary(
        encoding,
        (
            version,
            framing,
            payload == MultipartResponsePayload::Binary,
        ),
        label,
        "server",
        sink,
    );
    let nested = nested_response_parts(
        part_schema(schema, position, projector),
        encoding,
        version,
        projector,
        label,
        sink,
    );
    let scalar = match (payload, forms) {
        // A part admitting a text form and an object or an array decodes its text by the scalar its text side carries.
        (MultipartResponsePayload::Selected, PartForms::Mixed { text_scalar }) => text_scalar,
        _ => (matches!(
            payload,
            MultipartResponsePayload::Text | MultipartResponsePayload::Selected
        ) && nested.is_none())
        .then(|| scalar_part_kind(part, projector))
        .flatten(),
    };
    let decoded = text_part_decoded_type(
        payload == MultipartResponsePayload::Text
            && nested.is_none()
            && !declared.is_some_and(lists_json),
        part,
        projector,
    );
    let shape = MultipartResponseShape {
        payload,
        repeated,
        schema: schema.clone(),
        nested,
        selected,
        scalar,
        decoded,
    };
    (shape, refused)
}

/// The media a received part admitting both a text form and an object or an array (`PartForms::Mixed`) decodes by, as its sender sends it by its value: its text under `text/plain`, or under each `text/*` media type or range its Encoding Object lists when it lists nothing else, and an object or an array under `application/json`, the part's own Content-Type picking one, in every OpenAPI version.
/// `None` for any other part, and for a mixed part listing a media type that is not text, which decodes by `per_media_response_payloads` instead.
fn by_value_response_media(
    forms: PartForms,
    declared: Option<&[String]>,
) -> Option<Vec<(String, PayloadKind)>> {
    if !matches!(forms, PartForms::Mixed { .. }) {
        return None;
    }
    let mut selected = match declared {
        None => vec![("text/plain".to_owned(), PayloadKind::Text)],
        Some(declared) => declared
            .iter()
            .map(|value| {
                crate::media::canonical_encoding_content_type(value)
                    .ok()
                    .filter(|parsed| media_essence(&parsed.full).starts_with("text/"))
                    .map(|parsed| (parsed.full, PayloadKind::Text))
            })
            .collect::<Option<Vec<_>>>()?,
    };
    selected.push((JSON_PART_MEDIA.to_owned(), PayloadKind::Json));
    Some(selected)
}

/// The payload each declared media type of a part decodes to, when the part decodes by the media it arrives under, and nothing otherwise.
/// Under `FieldFraming::PerMedia`, a part that constrains nothing and whose media mix text and byte media does: bytes for a byte-only media type (`binary_only_media`) or an unframed `multipart/*` one (`unframed`, from `unframed_multipart_media`), JSON for a JSON one and text for any other, as the request side sends them, unless one of them leaves the payload undecided.
/// In any framing, so does a constrained part whose text decodes to a value it admits, whose media mix JSON and text (`json_text_media_payloads`).
fn per_media_response_payloads(
    schema: &SchemaNode,
    declared: &[String],
    part: (PartPosition, FieldFraming),
    unframed: &[bool],
    projector: &PrimitiveDomainProjector<'_>,
) -> Vec<(String, PayloadKind)> {
    let (position, framing) = part;
    if framing != FieldFraming::PerMedia || !unconstrained_part(schema, projector) {
        return json_text_media_payloads(schema, declared, position, projector);
    }
    // A media type that can match bytes and text alike (`*/*`, `application/*`, `message/*`), or a `multipart/*` range whose bytes a string would corrupt, leaves the part decoding by its own Content-Type.
    let arms = declared
        .iter()
        .enumerate()
        .map(|(index, value)| {
            let Ok(parsed) = crate::media::canonical_encoding_content_type(value) else {
                return Some((value.clone(), PayloadKind::Text));
            };
            let essence = media_essence(&parsed.full);
            let payload = if unframed.get(index).copied().unwrap_or(false)
                || binary_only_media(std::slice::from_ref(value))
            {
                PayloadKind::Binary
            } else if is_json(essence) {
                PayloadKind::Json
            } else if essence.starts_with("multipart/")
                || matches!(essence, "*/*" | "application/*" | "message/*")
            {
                return None;
            } else {
                PayloadKind::Text
            };
            Some((parsed.full, payload))
        })
        .collect::<Option<Vec<_>>>();
    let Some(arms) = arms else {
        return Vec::new();
    };
    let bytes = arms
        .iter()
        .filter(|(_, payload)| *payload == PayloadKind::Binary)
        .count();
    if bytes == 0 || bytes == arms.len() {
        return Vec::new();
    }
    arms
}

/// The payload each declared media type of a constrained part whose text decodes to a value it admits takes, classified as the request side sends it and the MSW handlers decode it (`content_payload_kind`): JSON for a JSON media type and text for any other, so a JSON part `"abc"` decodes to `abc` while a text one keeps its characters (§4.15.4.1: the part's own Content-Type says how it parses).
/// The text of a part carrying a scalar (`scalar_part_kind`) converts by its kind, so a part admitting only null decodes `null` under its JSON media and fails under its text one; any other part's text must be a string its schema admits.
/// Nothing when the part constrains nothing, since it decodes by its own Content-Type already; when it is an upload (`explicit_binary_upload`), which the request side sends as bytes under every media; when its text decodes to no value it admits, an object or an array, which then decodes as JSON (OASTS5114); or when the list does not mix JSON and text, since one payload then serves every declared media type.
fn json_text_media_payloads(
    schema: &SchemaNode,
    declared: &[String],
    position: PartPosition,
    projector: &PrimitiveDomainProjector<'_>,
) -> Vec<(String, PayloadKind)> {
    let text_decodes = scalar_part_kind(schema, projector).is_some()
        || matches!(part_forms(schema, projector), PartForms::Mixed { .. })
        || matches!(projector.project(schema), Projection::Known(domain) if domain.contains(Domain::STRING));
    if !text_decodes
        || unconstrained_part(schema, projector)
        || explicit_binary_upload(
            schema,
            position,
            projector,
            &mut HashSet::new(),
            &mut HashSet::new(),
        )
    {
        return Vec::new();
    }
    let resolved = projector.resolve_schema(schema).unwrap_or(schema);
    let arms = declared
        .iter()
        .map(|value| {
            let media = crate::media::canonical_encoding_content_type(value)
                .map_or_else(|()| value.clone(), |parsed| parsed.full);
            let payload =
                content_payload_kind(resolved, &media, position, projector, &mut HashSet::new());
            (media, payload)
        })
        .collect::<Vec<_>>();
    let json = arms
        .iter()
        .filter(|(_, payload)| *payload == PayloadKind::Json)
        .count();
    if json == 0 || json == arms.len() {
        return Vec::new();
    }
    arms
}

/// How a response part whose Encoding Object declares nesting decodes its own body (§4.15.2), as the request side splits it, or `None` when the part does not nest; nesting that cannot apply is reported (OASTS5116) where it declares `prefixEncoding` or `itemEncoding`.
/// A nested part's value with no array schema nests, its parts decoded by their own Content-Type, as an unconstrained response's are.
fn nested_response_parts(
    schema: &SchemaNode,
    encoding: Option<&EncodingObject>,
    version: OasVersion,
    projector: &PrimitiveDomainProjector<'_>,
    label: &str,
    sink: &mut DiagnosticSink,
) -> Option<MultipartResponsePlan> {
    let (source, nested) = match nested_media(schema, encoding, version) {
        NestedMedia::Plain => return None,
        NestedMedia::Ignored(encoding, reason) => {
            report_ignored_nesting(encoding, reason, label, sink);
            return None;
        }
        NestedMedia::Nests(encoding, nested) => (encoding, nested),
    };
    match positional_slots_of(&nested, projector, PositionalDirection::Response, true) {
        Ok(slots) => {
            let plan = positional_response_from(
                &nested,
                &slots,
                ResponseScope::Nested {
                    label,
                    source: &source.source,
                },
                projector,
                sink,
            );
            if let Some(index) =
                unnamed_form_data_item(&slots, projector).filter(|_| plan.is_none())
            {
                report_ignored_nesting(source, NotNested::UnnamedItem(index), label, sink);
            }
            plan.map(|plan| MultipartResponsePlan::Positional(Box::new(plan)))
        }
        Err(_)
            if nested.essence == "multipart/form-data"
                && collect_form_properties(&nested.schema, projector).is_ok() =>
        {
            Some(MultipartResponsePlan::Named(Box::new(
                multipart_response_plan(
                    &nested.schema,
                    &nested.encodings,
                    version,
                    FieldFraming::PerMedia,
                    projector,
                    sink,
                ),
            )))
        }
        Err(reason) => {
            report_ignored_nesting(source, NotNested::Shape(reason), label, sink);
            None
        }
    }
}

/// Reports a part's `prefixEncoding` and `itemEncoding` that describe no part, because the part does not nest (OASTS5116), once however many slots share the Encoding Object.
fn report_ignored_nesting(
    encoding: &EncodingObject,
    reason: NotNested,
    label: &str,
    sink: &mut DiagnosticSink,
) {
    // Only a part declaring at least one nested field gets here.
    let declared = [
        (!encoding.encodings.is_empty(), "encoding"),
        (!encoding.prefix_encodings.is_empty(), "prefixEncoding"),
        (encoding.item_encoding.is_some(), "itemEncoding"),
    ]
    .into_iter()
    .filter_map(|(present, field)| present.then_some(field))
    .collect::<Vec<_>>();
    let joined = declared.join(", ");
    let fields = match joined.rsplit_once(", ") {
        Some((head, last)) => format!("{head} and {last}"),
        None => joined,
    };
    let verb = if declared.len() == 1 { "is" } else { "are" };
    push_once(
        sink,
        source_diagnostic(
            CODE_POSITIONAL_ENCODING_IGNORED,
            format!(
                "nested {fields} on multipart part {label} {verb} ignored: {}",
                reason.reason()
            ),
            &encoding.source,
            Severity::Warning,
        ),
    );
}

/// Reports each declared `multipart/*` media type of a part carried as bytes because it is not framed (`unframed_multipart_media`), when its Encoding Object declares no nested fields; a part declaring nesting that cannot apply is reported as `OASTS5116` instead.
fn report_unframed_multipart(
    encoding: Option<&EncodingObject>,
    unframed: &[bool],
    label: &str,
    sink: &mut DiagnosticSink,
) {
    let Some(encoding) = encoding.filter(|encoding| !declares_nesting(encoding)) else {
        return;
    };
    let declared = encoding.content_type.as_deref().unwrap_or_default();
    for (value, _) in declared
        .iter()
        .zip(unframed)
        .filter(|(_, unframed)| **unframed)
    {
        push_once(
            sink,
            source_diagnostic(
                CODE_MULTIPART_PART_UNFRAMED,
                format!(
                    "multipart part {label} declares the multipart media type '{value}' but no nested encoding, prefixEncoding or itemEncoding, which oasts needs to frame its parts, so under that media type the part is sent and decoded as bytes"
                ),
                &encoding.source,
                Severity::Warning,
            ),
        );
    }
}

/// Reports each declared `multipart/*` media type of a part that names a `boundary` parameter, where the part's sender frames that media's body (`caller_framed_multipart_media`), so the declared boundary is ignored for the one the sender names in the part's `contentType`.
/// `part` is the OpenAPI version, the part's framing and whether it is sent as bytes; `sender` names who frames the body, the request's sender or a response's server.
fn report_caller_framed_boundary(
    encoding: Option<&EncodingObject>,
    part: (OasVersion, FieldFraming, bool),
    label: &str,
    sender: &str,
    sink: &mut DiagnosticSink,
) {
    let (version, framing, binary_upload) = part;
    let Some((encoding, declared)) = encoding
        .and_then(|encoding| Some((encoding, encoding.content_type.as_deref()?)))
        .filter(|(_, declared)| {
            declared.iter().any(|value| {
                value
                    .as_bytes()
                    .windows(b"boundary".len())
                    .any(|window| window.eq_ignore_ascii_case(b"boundary"))
            })
        })
    else {
        return;
    };
    let marked = caller_framed_multipart_media(encoding, declared, version, framing, binary_upload);
    for (value, _) in declared
        .iter()
        .zip(&marked)
        .filter(|(value, marked)| **marked && crate::media::declares_parameter(value, "boundary"))
    {
        push_once(
            sink,
            source_diagnostic(
                CODE_MULTIPART_BOUNDARY_IGNORED,
                format!(
                    "multipart part {label} declares a boundary parameter on its media type '{value}', which is ignored: the {sender} names the boundary its bytes use in the part's contentType"
                ),
                &encoding.source,
                Severity::Warning,
            ),
        );
    }
}

/// The payload a part decodes to under its declared `contentType`, and the first declared value that had to be refused.
///
/// A declared media type is honoured only when decoding by it can produce a value the part's schema admits: a JSON media type decodes as JSON, and a `text/*` one decodes as text only when the part's item schema admits a string.
/// Any other media type says nothing the decoder can act on, so the schema-derived `derived` stands for it.
/// A `text/*` value the schema refuses is reported only when the schema-derived decoding differs from text, because otherwise the part decodes exactly as declared anyway.
///
/// An unconstrained part whose declared media types are all binary-only decodes as bytes, as the request encoder sends such a part (`binary_only_part`).
///
/// The schema-derived decoding also stands in two more cases.
/// Any other unconstrained schema stays `Wire`: its type is `unknown`, so the part's own `Content-Type` can pick the decoding without contradicting a declared shape.
/// And a list whose alternatives decode differently cannot fix one decoding at generation time, while every one of them was declared acceptable.
fn declared_response_payload(
    resolved: &SchemaNode,
    declared: &[String],
    derived: MultipartResponsePayload,
    position: PartPosition,
    projector: &PrimitiveDomainProjector<'_>,
) -> (MultipartResponsePayload, Option<String>) {
    // A by-name part carries one element of a repeated property, so the element is what has to admit the text; a positional part carries the whole value.
    let item = match resolved {
        SchemaNode::Array { items, .. } if position == PartPosition::ByName => items.as_ref(),
        _ => resolved,
    };
    // The request rule, mirrored: an unconstrained part declared with byte media only is bytes.
    if binary_only_part(item, declared, projector) {
        return (MultipartResponsePayload::Binary, None);
    }
    if matches!(
        resolved,
        SchemaNode::Any { .. } | SchemaNode::Unknown { .. }
    ) {
        return (derived, None);
    }
    let admits_text = !projection_excludes_string(projector.project(item));
    let mut refused = None;
    let mut payload = None;
    let mut mixed = false;
    for value in declared {
        let media = crate::media::canonical_encoding_content_type(value)
            .map_or_else(|()| value.clone(), |parsed| parsed.full);
        let kind = if is_json(&media) {
            MultipartResponsePayload::Json
        } else if !media_essence(&media).starts_with("text/") {
            derived
        } else if admits_text {
            MultipartResponsePayload::Text
        } else {
            if derived != MultipartResponsePayload::Text {
                refused.get_or_insert_with(|| value.clone());
            }
            derived
        };
        match payload {
            None => payload = Some(kind),
            Some(first) => mixed |= first != kind,
        }
    }
    let payload = payload.filter(|_| !mixed).unwrap_or(derived);
    (payload, refused)
}

/// Classifies one part's payload, descending through `$ref` and array `items` exactly as the
/// request encoder's classifier does — a part carries one element of a repeated property, so the
/// item schema, not the array, is what decides.
///
/// The two arms that diverge from `default_part_media` are deliberate, because that function answers
/// "what may a caller hand in", and this one answers "what does the decoder produce":
///   - an unconstrained schema is `Wire` rather than a binary upload, since its rendered type is
///     `unknown` and a `Uint8Array` claim would be unfounded;
///   - a bare `enum`/`const` without a declared type stays a value, never bytes.
fn multipart_response_payload(
    schema: &SchemaNode,
    version: OasVersion,
    nested: bool,
    projector: &PrimitiveDomainProjector<'_>,
    visited: &mut HashSet<(String, String)>,
) -> MultipartResponsePayload {
    let resolved = projector.resolve_schema(schema).unwrap_or(schema);
    match resolved {
        SchemaNode::Any { .. } | SchemaNode::Unknown { .. } => MultipartResponsePayload::Wire,
        // The request classifier's OAS 3.2 rule: an array inside a part defaults to JSON.
        SchemaNode::Array { .. } if nested && version >= OasVersion::V3_2 => {
            MultipartResponsePayload::Json
        }
        SchemaNode::Array { items, .. } if enter_array_items(items, visited) => {
            multipart_response_payload(items, version, true, projector, visited)
        }
        // OAS 3.0's only binary spelling. OAS 3.1 replaced it with `contentEncoding`, which says the
        // string arrives already encoded and therefore stays text — the same reading the request
        // encoder takes (`default_part_media`), where `contentEncoding` clears `binary_upload`.
        SchemaNode::Primitive {
            ty: PrimitiveType::String,
            format,
            ..
        } if version == OasVersion::V3_0 && format.as_deref() == Some("binary") => {
            MultipartResponsePayload::Binary
        }
        _ => {
            let (media, _) =
                default_part_media(resolved, version, PartPosition::ByName, projector, visited);
            match content_payload_kind(resolved, media, PartPosition::ByName, projector, visited) {
                PayloadKind::Json => MultipartResponsePayload::Json,
                PayloadKind::Text | PayloadKind::Binary => MultipartResponsePayload::Text,
            }
        }
    }
}

fn response_table(
    operation: &crate::ir::Operation,
    oas_version: OasVersion,
    projector: &PrimitiveDomainProjector<'_>,
    sink: &mut DiagnosticSink,
) -> Vec<ResponsePlan> {
    let mut responses = operation.responses.iter().collect::<Vec<_>>();
    responses.sort_by(|left, right| {
        response_sort_key(&left.status).cmp(&response_sort_key(&right.status))
    });
    responses
        .into_iter()
        .map(|response| {
            let (match_key, kind) = match &response.status {
                ResponseStatus::Exact(value) => (value.clone(), ResponseMatchKind::Exact),
                ResponseStatus::Range(value) => (value.clone(), ResponseMatchKind::Range),
                ResponseStatus::Default => ("default".to_owned(), ResponseMatchKind::Default),
            };
            let mut claimed = response
                .media_types
                .iter()
                .map(|media| media.full.clone())
                .collect::<BTreeSet<_>>();
            let decoders = response
                .media_types
                .iter()
                .map(|media| classify_response_media(media, projector))
                .collect::<Vec<_>>();
            // The streamed entry each boundary-free key selects: a stream declared without a boundary, then each stream that claims its key without one, in document order.
            let mut stream_selectors = response
                .media_types
                .iter()
                .zip(&decoders)
                .filter(|(_, decoder)| is_multipart_stream(**decoder))
                .map(|(media, _)| (media.full.clone(), media.full.clone()))
                .collect::<BTreeMap<_, _>>();
            let media = response
                .media_types
                .iter()
                .zip(decoders)
                .map(|(media, decoder)| {
                    // The runtime discriminates response arms on the canonical full media type, so a
                    // parameter-differing key (e.g. `application/json;stream=watch`) produces a
                    // distinct arm. Decoding uses the essence plus the schema projection for the
                    // XML-family opaque-vs-structural distinction.
                    let multipart = match decoder {
                        DecoderClass::Multipart => Some(MultipartResponsePlan::Named(Box::new(
                            multipart_response_plan(
                                &media.schema,
                                &media.encodings,
                                oas_version,
                                FieldFraming::ByName,
                                projector,
                                sink,
                            ),
                        ))),
                        DecoderClass::MultipartPositional => {
                            positional_response_plan(media, &match_key, projector, sink)
                                .map(|plan| MultipartResponsePlan::Positional(Box::new(plan)))
                        }
                        DecoderClass::Streaming(StreamKind::Sequence(SequenceKind::Multipart)) => {
                            stream_response_plan(media, &match_key, projector, sink)
                        }
                        DecoderClass::Streaming(_)
                        | DecoderClass::Json
                        | DecoderClass::Xml
                        | DecoderClass::MultipartUnnamed
                        | DecoderClass::Text
                        | DecoderClass::Binary => None,
                    };
                    let content_type = if is_multipart_stream(decoder) {
                        let content_type = stream_content_type(&media.full, &mut claimed);
                        diagnose_stream_key_shadowed(
                            &match_key,
                            media,
                            &content_type,
                            &mut stream_selectors,
                            sink,
                        );
                        content_type
                    } else {
                        media.full.clone()
                    };
                    ResponseMediaPlan {
                        media: media.full.clone(),
                        content_type,
                        range_kind: media.range_kind,
                        decoder,
                        multipart,
                        schema: media.schema.clone(),
                        streaming_marked: media.streaming_marked,
                        source: media.source.clone(),
                    }
                })
                .collect::<Vec<_>>();
            let static_bodyless = operation.method.eq_ignore_ascii_case("head")
                || matches!(
                    &response.status,
                    ResponseStatus::Exact(value) if matches!(value.as_str(), "204" | "205" | "304")
                );
            let payload = if media.is_empty() {
                PayloadDisposition::NoPayload
            } else if static_bodyless {
                PayloadDisposition::StaticBodyless
            } else {
                PayloadDisposition::Payload
            };
            let content_type_discriminated = media.len() > 1
                || response
                    .media_types
                    .first()
                    .is_some_and(|entry| entry.range_kind != MediaRangeKind::Concrete);
            ResponsePlan {
                match_key,
                kind,
                media,
                payload,
                content_type_discriminated,
                has_headers: !response.headers.is_empty(),
                source: response.source.clone(),
            }
        })
        .collect()
}

/// The key a response entry streamed as multipart parts is selected by: its key without a declared `boundary`, since the server frames the stream under a boundary of its own and the decoder reads it from the received Content-Type (RFC 2046 §5.1.1).
/// Where another key of the response, declared or claimed earlier in document order, already spells that, the entry keeps its declared key, so no two entries of one response are selected by one key.
fn stream_content_type(full: &str, claimed: &mut BTreeSet<String>) -> String {
    // Only a concrete `multipart/*` content key streams its parts, and a content key parses.
    let unbounded = crate::media::content_key_without_parameter(full, "boundary")
        .expect("a multipart stream media type is well formed");
    if claimed.insert(unbounded.clone()) {
        unbounded
    } else {
        full.to_owned()
    }
}

fn is_multipart_stream(decoder: DecoderClass) -> bool {
    decoder == DecoderClass::Streaming(StreamKind::Sequence(SequenceKind::Multipart))
}

/// Warns on a streamed entry that keeps a declared `boundary` in its key because another streamed entry of the response is already selected without one: the server chooses the boundary each stream is framed under (RFC 2046 §5.1.1), so a `boundary` parameter does not tell the two media types apart.
/// Records the entry as the selector of its boundary-free key when it claimed that key.
fn diagnose_stream_key_shadowed(
    match_key: &str,
    media: &crate::ir::MediaType,
    content_type: &str,
    stream_selectors: &mut BTreeMap<String, String>,
    sink: &mut DiagnosticSink,
) {
    let unbounded = crate::media::content_key_without_parameter(&media.full, "boundary")
        .expect("a multipart stream media type is well formed");
    if content_type != media.full {
        stream_selectors.insert(unbounded, media.full.clone());
        return;
    }
    if unbounded == media.full {
        return;
    }
    if let Some(selector) = stream_selectors.get(&unbounded) {
        sink.push(source_diagnostic(
            CODE_STREAM_KEY_SHADOWED_BY_BOUNDARY,
            format!(
                "response '{match_key}' media '{}' is unreachable: it streams its parts by itemSchema as '{selector}' does, and a boundary parameter does not distinguish media types, since the server chooses the boundary each stream is framed under, so the client decodes a '{unbounded}' response with '{selector}' unless the server happens to choose the declared boundary",
                media.full
            ),
            &media.source,
            Severity::Warning,
        ));
    }
}

fn plan_parameters(
    operation: &Operation,
    projector: &PrimitiveDomainProjector<'_>,
    deep_object: DeepObjectEncoding,
    version: OasVersion,
    sink: &mut DiagnosticSink,
) -> Vec<ParameterPlan> {
    operation
        .parameters
        .iter()
        .filter_map(|parameter| {
            if parameter.location == ParamLocation::Header
                && forbidden_request_header_name(&parameter.name)
            {
                sink.push(source_diagnostic(
                    "OASTS5001",
                    format!(
                        "header parameter '{}' is dropped from the generated client because Fetch forbids setting that request header",
                        parameter.name
                    ),
                    &parameter.source,
                    Severity::Warning,
                ));
                return None;
            }
            let plan = parameter_plan(parameter, projector, deep_object, version);
            // A content media the client cannot serialize is carried as the caller's pre-serialized
            // string; the media type is present on this class by construction.
            if let Some(media) = &parameter.content_media_type
                && plan.caller_serialized
            {
                sink.push(source_diagnostic(
                    CODE_CONTENT_CALLER_SERIALIZED,
                    format!(
                        "parameter '{}' media type '{media}' is caller-serialized; input is the pre-serialized string",
                        parameter.name
                    ),
                    &parameter.source,
                    Severity::Warning,
                ));
            }
            if plan.resolved.style == ParamStyle::DeepObject && parameter.explode == Some(false) {
                // OAS 3.2 §4.12.2.2 settles what earlier versions left undefined: for deepObject, `explode` has no effect.
                sink.push(source_diagnostic(
                    CODE_DEEP_OBJECT_FALSE_EXPLODE,
                    if version >= OasVersion::V3_2 {
                        "explode: false has no effect with deepObject; treating as deepObject"
                    } else {
                        "explode: false with deepObject is undefined in OAS; treating as deepObject"
                    },
                    &parameter.source,
                    Severity::Warning,
                ));
            }
            if version >= OasVersion::V3_2
                && plan.resolved.location == ParamLocation::Cookie
                && matches!(plan.resolved.style, ParamStyle::Form | ParamStyle::Cookie)
                && parameter.explode == Some(false)
            {
                sink.push(source_diagnostic(
                    CODE_COOKIE_FALSE_EXPLODE,
                    format!(
                        "cookie parameter '{}' declares explode: false, which OpenAPI 3.2 makes invalid for cookies because a non-exploded value joins with ',', a character a Cookie header cannot carry unencoded",
                        parameter.name
                    ),
                    &parameter.source,
                    Severity::Error,
                ));
            }
            if version >= OasVersion::V3_2
                && parameter.allow_reserved
                && plan.resolved.location == ParamLocation::Cookie
                && plan.resolved.style == ParamStyle::Form
                && projector.may_admit_collection(&parameter.schema)
            {
                sink.push(source_diagnostic(
                    CODE_COOKIE_COLLECTION_ALLOW_RESERVED_IGNORED,
                    format!(
                        "cookie parameter '{}' ignores allowReserved: true because its schema admits or may admit an array or an object, and the Cookie header cannot carry the ',' that separates the members; it is serialized as without allowReserved",
                        parameter.name
                    ),
                    &parameter.source,
                    Severity::Warning,
                ));
            }
            let projection = projector.project(&parameter.schema);
            if invalid_style_combination(
                plan.resolved.location,
                plan.resolved.style,
                plan.resolved.explode,
                projection,
                deep_object,
            ) {
                sink.push(source_diagnostic(
                    "OASTS5004",
                    format!(
                        "parameter '{}' has an unsupported {:?} serialization combination{}",
                        parameter.name,
                        plan.resolved.style,
                        extended_remedy(
                            plan.resolved.location,
                            plan.resolved.style,
                            plan.resolved.explode,
                            projection,
                            deep_object,
                        )
                    ),
                    &parameter.source,
                    Severity::Error,
                ));
            }
            Some(plan)
        })
        .collect()
}

fn invalid_style_combination(
    location: ParamLocation,
    style: ParamStyle,
    explode: bool,
    projection: Projection,
    deep_object: DeepObjectEncoding,
) -> bool {
    let legal = match location {
        ParamLocation::Path => matches!(
            style,
            ParamStyle::Matrix | ParamStyle::Label | ParamStyle::Simple
        ),
        ParamLocation::Query => matches!(
            style,
            ParamStyle::Form
                | ParamStyle::SpaceDelimited
                | ParamStyle::PipeDelimited
                | ParamStyle::DeepObject
        ),
        ParamLocation::Header => style == ParamStyle::Simple,
        // OAS 3.1 §4.8.12: `form` is the only style defined for `in: cookie`; OAS 3.2 §4.12.3 adds `cookie`, which parsing admits from 3.2 on only.
        ParamLocation::Cookie => matches!(style, ParamStyle::Form | ParamStyle::Cookie),
    };
    if !legal {
        return true;
    }
    match (style, projection) {
        (ParamStyle::SpaceDelimited | ParamStyle::PipeDelimited, Projection::Known(domain)) => {
            explode
                || !(domain_is_required_with_optional_null(domain, Domain::ARRAY)
                    || domain_is_required_with_optional_null(domain, Domain::OBJECT))
        }
        // OpenAPI defines `deepObject` for `object` only, so strict admits nothing else. Bracket-path
        // encoding is total over shapes — an array brackets by index, a scalar is the same rule at
        // depth zero — so extended admits every projection and the schema's type stops deciding.
        // The axes that still reject are unchanged: an illegal location/style pair above, and
        // `explode: false`, which is a different question from the schema's type.
        (ParamStyle::DeepObject, Projection::Known(domain)) => {
            deep_object == DeepObjectEncoding::Strict
                && !domain_is_required_with_optional_null(domain, Domain::OBJECT)
        }
        (
            ParamStyle::SpaceDelimited | ParamStyle::PipeDelimited | ParamStyle::DeepObject,
            Projection::Unsupported,
        ) => false,
        _ => false,
    }
}

/// The remedy clause appended to `OASTS5004` when the only thing rejecting this combination is the
/// strict `deepObject` reading — the one axis a user can move without editing a document they may
/// not own. Every other rejection (an illegal location/style pair, `explode: false`, a delimited
/// style over a scalar) is unaffected by the compat setting, so naming it there would send the
/// reader after a switch that cannot help.
fn extended_remedy(
    location: ParamLocation,
    style: ParamStyle,
    explode: bool,
    projection: Projection,
    deep_object: DeepObjectEncoding,
) -> &'static str {
    if deep_object == DeepObjectEncoding::Strict
        && !invalid_style_combination(
            location,
            style,
            explode,
            projection,
            DeepObjectEncoding::Extended,
        )
    {
        "; OpenAPI leaves deepObject undefined for arrays and scalars, so it is rejected by default — set compat.deepObjectEncoding: extended to encode it as a bracket path"
    } else {
        ""
    }
}

fn domain_is_required_with_optional_null(domain: Domain, required: Domain) -> bool {
    domain.contains(required) && domain.intersect(required.union(Domain::NULL)) == domain
}

fn diagnose_security(
    operation: &Operation,
    security: &[SecurityRequirement],
    ir: &Ir,
    sink: &mut DiagnosticSink,
) {
    let reachable = reachable_schemes(security, ir);
    for scheme in &reachable {
        if let SecKind::ApiKey {
            location: ParamLocation::Header,
            name,
        } = &scheme.kind
        {
            if forbidden_request_header_name(name) {
                sink.push(source_diagnostic(
                    "OASTS5001",
                    format!(
                        "header API key '{}' uses Fetch-forbidden header '{}'",
                        scheme.name, name
                    ),
                    &scheme.source,
                    Severity::Error,
                ));
            }
            if matches!(
                name.to_ascii_lowercase().as_str(),
                "accept" | "content-type"
            ) {
                sink.push(source_diagnostic(
                    "OASTS5002",
                    format!(
                        "header API key '{}' collides with operation-owned header '{}'",
                        scheme.name, name
                    ),
                    &scheme.source,
                    Severity::Error,
                ));
            }
        }
        if let Some((location, key)) = security_wire_key(scheme) {
            for parameter in &operation.parameters {
                if parameter.location == location
                    && wire_names_equal(location, &parameter.name, &key)
                {
                    sink.push(source_diagnostic(
                        "OASTS5003",
                        format!(
                            "security scheme '{}' collides with parameter '{}' at the same wire key",
                            scheme.name, parameter.name
                        ),
                        &scheme.source,
                        Severity::Error,
                    ));
                }
            }
        }
    }
    for alternative in security {
        let schemes = alternative
            .iter()
            .filter_map(|(name, _)| {
                ir.security_schemes
                    .iter()
                    .find(|scheme| &scheme.name == name)
            })
            .collect::<Vec<_>>();
        for (index, left) in schemes.iter().enumerate() {
            let Some((left_location, left_key)) = security_wire_key(left) else {
                continue;
            };
            for right in &schemes[index + 1..] {
                let Some((right_location, right_key)) = security_wire_key(right) else {
                    continue;
                };
                if left_location == right_location
                    && wire_names_equal(left_location, &left_key, &right_key)
                {
                    sink.push(source_diagnostic(
                        "OASTS5003",
                        format!(
                            "AND security alternative maps incompatible schemes '{}' and '{}' to one wire key",
                            left.name, right.name
                        ),
                        &right.source,
                        Severity::Error,
                    ));
                }
            }
        }
    }
}

/// Operation label for auth diagnostics: `operationId`, else `METHOD source`.
fn operation_label(operation: &Operation) -> String {
    operation.operation_id.as_deref().map_or_else(
        || format!("{} {}", operation.wire_method(), operation.source.display()),
        str::to_owned,
    )
}

/// A security scheme resolved by name, with its oauth2 declared scopes precomputed. Non-oauth2
/// schemes carry an empty `declared_scopes`, which their planning never reads.
struct SchemeLookup<'ir> {
    scheme: &'ir NamedSecurityScheme,
    declared_scopes: Vec<&'ir str>,
}

/// Indexes the document's security schemes by name once, so per-operation auth planning resolves a
/// scheme in O(1) and never recomputes its declared scopes. Keeps the first scheme for a duplicated
/// name, matching the earlier `Iterator::find` (first match).
fn index_security_schemes(ir: &Ir) -> HashMap<&str, SchemeLookup<'_>> {
    let mut index = HashMap::new();
    for scheme in &ir.security_schemes {
        index
            .entry(scheme.name.as_str())
            .or_insert_with(|| SchemeLookup {
                scheme,
                declared_scopes: match &scheme.kind {
                    SecKind::OAuth2 { flows, .. } => flows.declared_scopes(),
                    _ => Vec::new(),
                },
            });
    }
    index
}

/// Resolves effective security into ordered OR alternatives. Every spec-legal security scheme
/// kind is representable; spec-illegal kinds remain fatal through OASTS5401 so the client never
/// silently drops a documented auth member.
fn plan_auth(
    operation: &Operation,
    security: &[SecurityRequirement],
    schemes: &HashMap<&str, SchemeLookup<'_>>,
    oas_version: OasVersion,
    sink: &mut DiagnosticSink,
) -> Vec<AuthAlternative> {
    security
        .iter()
        .map(|alternative| {
            alternative
                .iter()
                .filter_map(|(name, scopes)| {
                    auth_scheme_use(operation, name, scopes, schemes, oas_version, sink)
                })
                .collect()
        })
        .collect()
}

fn auth_scheme_use(
    operation: &Operation,
    name: &str,
    scopes: &[String],
    schemes: &HashMap<&str, SchemeLookup<'_>>,
    oas_version: OasVersion,
    sink: &mut DiagnosticSink,
) -> Option<AuthSchemeUse> {
    let Some(lookup) = schemes.get(name) else {
        // From OpenAPI 3.2 a key may also be a URI reference to a Security Scheme Object; the parser has already renamed every one that resolves.
        let undeclared = if oas_version >= OasVersion::V3_2 {
            "which is neither declared in components.securitySchemes nor a URI reference that resolves to a Security Scheme Object"
        } else {
            "which is not declared in components.securitySchemes"
        };
        sink.push(source_diagnostic(
            "OASTS5402",
            format!(
                "operation '{}' security requirement references security scheme '{name}', {undeclared}",
                operation_label(operation)
            ),
            &operation.source,
            Severity::Error,
        ));
        return None;
    };
    let scheme = lookup.scheme;
    match &scheme.kind {
        SecKind::OAuth2 { .. } => {
            for scope in scopes {
                if !lookup.declared_scopes.contains(&scope.as_str()) {
                    sink.push(source_diagnostic(
                        CODE_OAUTH2_REQUIREMENT_SCOPE,
                        format!(
                            "security requirement scope '{scope}' is not declared by oauth2 scheme '{}'",
                            scheme.name
                        ),
                        &operation.source,
                        Severity::Warning,
                    ));
                }
            }
        }
        SecKind::OpenIdConnect { .. } => {
            // OpenID Connect scopes are IdP-defined and invisible to the document.
        }
        _ if oas_version == OasVersion::V3_0 && !scopes.is_empty() => {
            sink.push(source_diagnostic(
                CODE_NON_OAUTH_REQUIREMENT_SCOPES,
                format!(
                    "security requirement for '{}' must not list scopes in OpenAPI 3.0",
                    scheme.name
                ),
                &operation.source,
                Severity::Error,
            ));
        }
        _ => {}
    }
    let kind = match &scheme.kind {
        SecKind::Http { scheme: raw, .. } => match raw.to_ascii_lowercase().as_str() {
            "basic" => Some(AuthKind::Basic),
            "bearer" => Some(AuthKind::Bearer),
            _ => Some(AuthKind::HttpScheme {
                scheme: raw.clone(),
            }),
        },
        SecKind::ApiKey {
            location: ParamLocation::Header,
            name,
        } => Some(AuthKind::ApiKeyHeader { name: name.clone() }),
        SecKind::ApiKey {
            location: ParamLocation::Query,
            name,
        } => Some(AuthKind::ApiKeyQuery { name: name.clone() }),
        SecKind::ApiKey {
            location: ParamLocation::Cookie,
            name,
        } => Some(AuthKind::ApiKeyCookie { name: name.clone() }),
        SecKind::OAuth2 { .. } => Some(AuthKind::OAuth2),
        SecKind::OpenIdConnect { .. } => Some(AuthKind::OpenIdConnect),
        SecKind::MutualTls => Some(AuthKind::MutualTls),
        SecKind::ApiKey {
            location: ParamLocation::Path,
            ..
        }
        | SecKind::Other => {
            sink.push(source_diagnostic(
                "OASTS5401",
                format!(
                    "operation '{}' security scheme '{}' uses an unrecognized security scheme kind, which the fetch client cannot serialize",
                    operation_label(operation),
                    scheme.name
                ),
                &scheme.source,
                Severity::Error,
            ));
            None
        }
    };
    kind.map(|kind| AuthSchemeUse {
        name: scheme.name.clone(),
        kind,
        scopes: scopes.to_vec(),
    })
}

pub(crate) fn reachable_schemes<'ir>(
    security: &[SecurityRequirement],
    ir: &'ir Ir,
) -> Vec<&'ir NamedSecurityScheme> {
    let names = security
        .iter()
        .flatten()
        .map(|(name, _)| name)
        .collect::<BTreeSet<_>>();
    names
        .into_iter()
        .filter_map(|name| {
            ir.security_schemes
                .iter()
                .find(|scheme| &scheme.name == name)
        })
        .collect()
}

/// The wire names of the API keys `security` reaches in `location`, each once and in sorted order.
pub(crate) fn reachable_api_key_names<'ir>(
    security: &[SecurityRequirement],
    ir: &'ir Ir,
    location: ParamLocation,
) -> BTreeSet<&'ir str> {
    reachable_schemes(security, ir)
        .into_iter()
        .filter_map(|scheme| match &scheme.kind {
            SecKind::ApiKey {
                location: key_location,
                name,
            } if *key_location == location => Some(name.as_str()),
            SecKind::ApiKey { .. }
            | SecKind::Http { .. }
            | SecKind::OAuth2 { .. }
            | SecKind::OpenIdConnect { .. }
            | SecKind::MutualTls
            | SecKind::Other => None,
        })
        .collect()
}

/// An exploded `style: cookie` object sends each declared property as a cookie of that name, so a property named like a cookie API key would send that key's cookie a second time (`OASTS5003`, as for a cookie parameter of that name).
fn diagnose_cookie_object_security(
    plans: &[ParameterPlan],
    security: &[SecurityRequirement],
    ir: &Ir,
    projector: &PrimitiveDomainProjector<'_>,
    sink: &mut DiagnosticSink,
) {
    let mut objects = plans
        .iter()
        .filter(|plan| plan.resolved.helper == HelperId::CookieStyle)
        .peekable();
    if objects.peek().is_none() {
        return;
    }
    let keys = reachable_schemes(security, ir)
        .into_iter()
        .filter_map(|scheme| match &scheme.kind {
            SecKind::ApiKey {
                location: ParamLocation::Cookie,
                name,
            } => Some((scheme, name.as_str())),
            SecKind::ApiKey { .. }
            | SecKind::Http { .. }
            | SecKind::OAuth2 { .. }
            | SecKind::OpenIdConnect { .. }
            | SecKind::MutualTls
            | SecKind::Other => None,
        })
        .collect::<Vec<_>>();
    if keys.is_empty() {
        return;
    }
    for plan in objects {
        let Ok(properties) = collect_form_properties(&plan.schema, projector) else {
            continue;
        };
        for property in properties {
            for (scheme, _) in keys.iter().filter(|(_, key)| *key == property.name) {
                sink.push(source_diagnostic(
                    "OASTS5003",
                    format!(
                        "security scheme '{}' collides with property '{}' of cookie parameter '{}' at the same wire key",
                        scheme.name, property.name, plan.name
                    ),
                    &scheme.source,
                    Severity::Error,
                ));
            }
        }
    }
}

/// An exploded `style: cookie` object sends each declared property as a cookie of that name, so a property named like another cookie parameter of the operation would send that parameter's cookie a second time (`OASTS5003`, as for a cookie API key of that name). A cookie parameter's cookie is named either as written or percent-encoded, the form and content styles' spelling, so a property spelling either collides, as the client refuses it at call time.
fn diagnose_cookie_object_parameters(
    operation: &Operation,
    plans: &[ParameterPlan],
    projector: &PrimitiveDomainProjector<'_>,
    sink: &mut DiagnosticSink,
) {
    let mut objects = plans
        .iter()
        .filter(|plan| plan.resolved.helper == HelperId::CookieStyle)
        .peekable();
    if objects.peek().is_none() {
        return;
    }
    let cookies = operation
        .parameters
        .iter()
        .filter(|parameter| parameter.location == ParamLocation::Cookie)
        .map(|parameter| (parameter, percent_encoded_name(&parameter.name)))
        .collect::<Vec<_>>();
    for plan in objects {
        let Ok(properties) = collect_form_properties(&plan.schema, projector) else {
            continue;
        };
        for property in properties {
            for (parameter, _) in cookies.iter().filter(|(parameter, encoded)| {
                parameter.name != plan.name
                    && (parameter.name == property.name || *encoded == property.name)
            }) {
                sink.push(source_diagnostic(
                    "OASTS5003",
                    format!(
                        "cookie parameter '{}' collides with property '{}' of cookie parameter '{}' at the same wire key",
                        parameter.name, property.name, plan.name
                    ),
                    &plan.source,
                    Severity::Error,
                ));
            }
        }
    }
}

/// `name` percent-encoded as one URI component, every byte outside RFC 3986's unreserved set written as `%XX` in uppercase, as the client writes a form or content cookie's name.
fn percent_encoded_name(name: &str) -> String {
    let mut encoded = String::with_capacity(name.len());
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// A query API key is appended to the query string the querystring produced. For a form-urlencoded querystring a field declared under the same name would reach the wire twice (`OASTS5003`, as for a query parameter), while a key only an open schema admits is never serialized, as in a form request body, so it cannot collide. Any other media type stops describing the query string once a pair is appended (`OASTS5009`).
fn diagnose_querystring_security(
    querystring: &QuerystringPlan,
    security: &[SecurityRequirement],
    ir: &Ir,
    sink: &mut DiagnosticSink,
) {
    for scheme in reachable_schemes(security, ir) {
        let SecKind::ApiKey {
            location: ParamLocation::Query,
            name,
        } = &scheme.kind
        else {
            continue;
        };
        let QuerystringEncoding::FormUrlencoded { fields } = &querystring.encoding else {
            sink.push(source_diagnostic(
                CODE_QUERY_KEY_AFTER_QUERYSTRING,
                format!(
                    "query API key '{}' is appended to querystring parameter '{}', whose value then no longer is the whole query string its media type describes",
                    scheme.name, querystring.name
                ),
                &querystring.source,
                Severity::Warning,
            ));
            continue;
        };
        for field in fields.iter().filter(|field| &field.name == name) {
            sink.push(source_diagnostic(
                "OASTS5003",
                format!(
                    "security scheme '{}' collides with querystring field '{}' at the same wire key",
                    scheme.name, field.name
                ),
                &scheme.source,
                Severity::Error,
            ));
        }
    }
}

fn security_wire_key(scheme: &NamedSecurityScheme) -> Option<(ParamLocation, String)> {
    match &scheme.kind {
        SecKind::ApiKey { location, name } => Some((*location, name.clone())),
        SecKind::Http { .. } | SecKind::OAuth2 { .. } | SecKind::OpenIdConnect { .. } => {
            Some((ParamLocation::Header, "authorization".to_owned()))
        }
        SecKind::MutualTls | SecKind::Other => None,
    }
}

fn wire_names_equal(location: ParamLocation, left: &str, right: &str) -> bool {
    if location == ParamLocation::Header {
        left.eq_ignore_ascii_case(right)
    } else {
        left == right
    }
}

fn diagnose_base_url(operation: &Operation, base_url: &BaseUrlPlan, sink: &mut DiagnosticSink) {
    let BaseUrlPlan::Server { index, servers } = base_url else {
        return;
    };
    let index = *index as usize;
    if servers.get(index).is_none() {
        sink.push(source_diagnostic(
            "OASTS5301",
            format!("operation has no effective server at index {index}"),
            &operation.source,
            Severity::Error,
        ));
    }
}

fn has_relative_server_url(base_url: &BaseUrlPlan) -> bool {
    let BaseUrlPlan::Server { servers, .. } = base_url else {
        return false;
    };
    servers.iter().any(|server| {
        let mut substituted = server.url.clone();
        for (name, variable) in &server.variables {
            substituted = substituted.replace(&format!("{{{name}}}"), &variable.default);
        }
        !is_absolute_url(&substituted)
    })
}

/// Multipart-only admission matrix for an explicit encoding `style`/`explode` keyword (OASTS5112).
///
/// The OAS 3.1.1 Encoding Object defines per-part serialization for a narrow set of shapes: a
/// primitive — text or binary alike, any style/explode — always maps to its existing scalar
/// payload, and an array of primitives maps to `form`+`explode:true` repeated parts (the spec
/// default, whether explicit or defaulted). Every other combination — `form`+`explode:false`, the
/// delimited/deep styles at any explode, or any shape that resolves to a JSON part (an object, or
/// an array whose items do) — has no defined per-part wire mapping, so it is rejected here rather
/// than letting the emitter reuse the JSON-with-no-content-type shortcut it takes for unstyled
/// object fields.
///
/// "Resolves to a JSON part" reuses `default_part_media` — the same classifier `content_field_parts`
/// (field-payload planning) already applies to this field — rather than a raw domain-bit test, for
/// two reasons that both matter here:
///   - An allOf-of-objects schema lowers to a synthetic `AllOf` node, never a `SchemaNode::Object`;
///     `default_part_media`'s catch-all (`projector.project(resolved) == Known(OBJECT)`) already
///     handles it, so this stays caught as object-shaped instead of falling through as unclassified.
///   - A schemaless 3.1 field (`SchemaNode::Any`/`Finite`) is the *only* way to express a binary
///     upload in 3.1 (`default_part_media`'s dedicated arm), but projects to `Domain::FULL` — which
///     includes the `OBJECT` bit. A domain-bit test would misclassify it as object-shaped and
///     reject the binary-passthrough case the admission matrix must support; `default_part_media`
///     resolves it to `application/octet-stream`, not JSON, so it correctly passes through here.
fn multipart_style_admission_rejected(
    style: ParamStyle,
    explode: bool,
    schema: &SchemaNode,
    version: OasVersion,
    projector: &PrimitiveDomainProjector<'_>,
) -> bool {
    let is_array = matches!(
        projector.project(schema),
        Projection::Known(domain) if domain.contains(Domain::ARRAY)
    );
    if is_array {
        let items_are_object =
            array_item_media(schema, version, projector) == Some(JSON_PART_MEDIA);
        items_are_object || style != ParamStyle::Form || !explode
    } else {
        default_part_media(
            schema,
            version,
            PartPosition::ByName,
            projector,
            &mut HashSet::new(),
        )
        .0 == JSON_PART_MEDIA
    }
}

/// The default part media of a resolved `Array` node's item schema, via the same
/// `default_part_media` classifier. Anything else — a `Tuple`, or a shape the projector cannot
/// resolve down to a concrete `Array` node — reports `None` so
/// `multipart_style_admission_rejected` falls back to the array-of-primitives branch rather than
/// guessing at item shape.
fn array_item_media(
    schema: &SchemaNode,
    version: OasVersion,
    projector: &PrimitiveDomainProjector<'_>,
) -> Option<&'static str> {
    match projector.resolve_schema(schema) {
        Some(SchemaNode::Array { items, .. }) => Some(
            default_part_media_impl(
                items,
                version,
                resolved_content_encoding(items, projector, &mut HashSet::new()),
                true,
                projector,
                &mut HashSet::new(),
                &mut HashSet::new(),
            )
            .0,
        ),
        _ => None,
    }
}

/// The consequences that close a warning on a request body streamed by `itemSchema` that no call can send, whose checks the client calls as `checks`: a stream fails once it is read, and beside a media range a call can also pass a payload typed for another media type.
fn stream_tail(checks: MemberChecks) -> String {
    match checks {
        MemberChecks::Called => {
            ", so every call with this body fails with outcome \"network\" once its stream is read"
                .to_owned()
        }
        MemberChecks::Declared => beside_range(
            "every call that selects this media type with a payload of its type fails with outcome \"network\" once its stream is read",
            STREAM_PAYLOAD,
        ),
    }
}

/// `plan` is the request body plan of `media`, or `None` for a querystring, whose parts are never framed.
fn diagnose_form_media(
    media: &MediaType,
    plan: Option<&BodyPlan>,
    projector: &PrimitiveDomainProjector<'_>,
    deep_object: DeepObjectEncoding,
    checks: MemberChecks,
    sink: &mut DiagnosticSink,
) {
    let multipart = media.essence.starts_with("multipart/");
    if !multipart && media.essence != "application/x-www-form-urlencoded" {
        return;
    }
    // A stream of parts has no properties to name them by either: its single slot is diagnosed as the rest slot of array-modelled form data is, and its item schema is never read as an object of named parts.
    if let Some(slot) = stream_slot(media) {
        if matches!(
            projector
                .resolve_schema(&slot.schema)
                .unwrap_or(&slot.schema),
            SchemaNode::Never { .. }
        ) {
            sink.push(source_diagnostic(
                CODE_MULTIPART_BODY_UNSENDABLE,
                format!(
                    "request body media '{}' streams its parts by itemSchema but its item schema admits no part, and a multipart body carries at least one part (RFC 2046 §5.1.1){}",
                    media.full,
                    stream_tail(checks)
                ),
                &media.source,
                Severity::Warning,
            ));
        } else if let Some(part) = positional_request_part(media, &slot, projector)
            && let Some(dead) = dead_stream_slot(&part, projector)
        {
            sink.push(source_diagnostic(
                CODE_MULTIPART_BODY_UNSENDABLE,
                format!(
                    "request body media '{}' streams its parts by itemSchema but {}, and a multipart body carries at least one part (RFC 2046 §5.1.1){}",
                    media.full,
                    dead_stream_part(&part.naming, dead, CLIENT_NEVER_SENDS),
                    stream_tail(checks)
                ),
                &media.source,
                Severity::Warning,
            ));
        }
        if media.essence == "multipart/form-data" {
            let slots = PositionalSlots {
                prefix: Vec::new(),
                rest: Some(slot),
            };
            diagnose_array_form_data(
                media,
                &slots,
                true,
                NestedScope::Unframed,
                projector,
                deep_object,
                sink,
            );
        }
        return;
    }
    let nested = plan.map_or(NestedScope::Unframed, |plan| {
        NestedScope::of(media, plan, checks)
    });
    // A body encoded by position has no properties to name its parts by: array-modelled form data is diagnosed slot by slot, and the parts of any other multipart body by `diagnose_positional_media`.
    if let Some(slots) = positional_slots(media, projector) {
        // The parts are diagnosed as the body is planned: a form-data slot that names no part is refused (OASTS5106), so its body is never planned, and a `+json` key is planned as one JSON value, which frames no part.
        if let Some(BodyPlan::PositionalMultipart { parts, .. }) = plan {
            diagnose_positional_inhabitance(media, parts, checks, projector, sink);
        }
        if media.essence == "multipart/form-data" {
            diagnose_array_form_data(media, &slots, false, nested, projector, deep_object, sink);
        }
        return;
    }
    // Only `multipart/form-data` frames named parts, so no property of another multipart body names one: oasts sends it as the caller's bytes, or, under a `+json` key, as one JSON value.
    if multipart && media.essence != "multipart/form-data" {
        if !matches!(plan, Some(BodyPlan::Json { .. })) {
            sink.push(unframed_multipart_diagnostic(media, projector));
        }
        return;
    }
    if media.essence == "multipart/form-data" && media_stream_kind(media).is_none() {
        diagnose_named_inhabitance(media, checks, projector, sink);
    }
    let properties = match collect_form_properties(&media.schema, projector) {
        Ok(properties) => properties,
        Err(error) => {
            sink.push(form_properties_diagnostic(media, error));
            return;
        }
    };
    for property in properties.into_iter() {
        let encoding = media
            .encodings
            .iter()
            .find(|(field, _)| field == property.name)
            .map(|(_, encoding)| encoding);
        diagnose_form_field(
            &FormFieldDiagnosis {
                name: property.name,
                schema: property.schema.as_ref(),
                encoding,
                named: true,
                position: PartPosition::ByName,
            },
            media,
            multipart,
            nested,
            projector,
            deep_object,
            sink,
        );
    }
}

/// A form field to diagnose: the name its messages use, its value schema, its Encoding Object, and whether `name` is the part name the encoder writes, which a caller-named part of array-modelled form data only gets at call time.
struct FormFieldDiagnosis<'a> {
    name: &'a str,
    schema: &'a SchemaNode,
    encoding: Option<&'a EncodingObject>,
    named: bool,
    /// How the field's value maps onto parts, which decides the value a nested part carries.
    position: PartPosition,
}

fn diagnose_form_field(
    field: &FormFieldDiagnosis<'_>,
    media: &MediaType,
    multipart: bool,
    nested: NestedScope<'_>,
    projector: &PrimitiveDomainProjector<'_>,
    deep_object: DeepObjectEncoding,
    sink: &mut DiagnosticSink,
) {
    let name = field.name;
    let schema = field.schema;
    let encoding = field.encoding;
    if multipart && field.named && contains_control(name) {
        sink.push(source_diagnostic(
            "OASTS5101",
            format!(
                "multipart field name {name:?} contains a control byte and cannot be represented"
            ),
            &schema.meta().source,
            Severity::Error,
        ));
    }
    if multipart
        && media.oas_version == OasVersion::V3_0
        && encoding.is_some_and(EncodingObject::has_rfc6570_fields)
    {
        // The enclosing condition reached this block through `encoding.is_some_and`.
        let encoding = encoding.expect("multipart style keywords require an Encoding Object");
        sink.push(source_diagnostic(
            CODE_MULTIPART_30_STYLE_IGNORED,
            "multipart encoding style keywords apply only to urlencoded bodies in OpenAPI 3.0 and are ignored",
            &encoding.source,
            Severity::Warning,
        ));
    }
    let style_applicable = encoding.is_some_and(|encoding| {
        (!multipart || media.oas_version >= OasVersion::V3_1) && encoding.has_rfc6570_fields()
    });
    if style_applicable {
        // `style_applicable` can be true only through `Option::is_some_and` above.
        let encoding = encoding.expect("style applicability requires an Encoding Object");
        if encoding.content_type.is_some() {
            sink.push(source_diagnostic(
                CODE_URLENCODED_CONTENT_TYPE_IGNORED,
                format!(
                    "urlencoded field '{name}' declares explicit serialization so encoding.contentType is ignored"
                ),
                &encoding.source,
                Severity::Warning,
            ));
        }
        let style = encoding.style.unwrap_or(ParamStyle::Form);
        let explode = encoding.explode.unwrap_or(style == ParamStyle::Form);
        let projection = projector.project(schema);
        if invalid_style_combination(
            ParamLocation::Query,
            style,
            explode,
            projection,
            deep_object,
        ) {
            let remedy = extended_remedy(
                ParamLocation::Query,
                style,
                explode,
                projection,
                deep_object,
            );
            sink.push(source_diagnostic(
                "OASTS5004",
                format!(
                    "encoding for field '{name}' has an unsupported {style:?} serialization combination{remedy}"
                ),
                &encoding.source,
                Severity::Error,
            ));
        }
        // Multipart-only: 3.0 multipart style keywords never reach this branch (`style_applicable` requires `multipart => >= V3_1`), so `multipart` alone is the correct 3.1-or-later gate. Independent of the query-legality check above — both can fire on the same field, since they test different things: whether the style/explode combination is legal at all, and whether multipart defines any per-part wire mapping for it.
        if multipart
            && multipart_style_admission_rejected(
                style,
                explode,
                schema,
                media.oas_version,
                projector,
            )
        {
            sink.push(source_diagnostic(
                CODE_MULTIPART_STYLE_UNDEFINED,
                format!(
                    "multipart field '{name}' has no defined per-part serialization for {style:?}/explode={explode} with this schema shape; use encoding.contentType instead"
                ),
                &encoding.source,
                Severity::Error,
            ));
        }
    } else {
        if let Some(encoding) = encoding
            && let Some(values) = &encoding.content_type
        {
            for value in values {
                if crate::media::canonical_encoding_content_type(value).is_err() {
                    sink.push(source_diagnostic(
                        "OASTS5105",
                        format!(
                            "encoding contentType value {value:?} is malformed or has a control/non-ASCII parameter value"
                        ),
                        &encoding.source,
                        Severity::Error,
                    ));
                }
            }
        }
        // A urlencoded body is a text format (OAS 3.1.1), so a field whose default part media is
        // binary has no representation; require multipart or base64url instead of silently
        // corrupting the wire. Independent of the content-type check above: an explicit
        // `encoding.contentType` overrides the *declared* media but cannot make a binary schema
        // representable in a text format, so the shape check runs on both content paths.
        if !multipart
            && default_part_media(
                schema,
                media.oas_version,
                PartPosition::ByName,
                projector,
                &mut HashSet::new(),
            )
            .1
        {
            sink.push(source_diagnostic(
                "OASTS5107",
                format!(
                    "form field '{name}' has a binary payload that application/x-www-form-urlencoded cannot represent; use multipart/form-data for binary uploads or base64-encode the value (type: string, contentEncoding: base64url)"
                ),
                &schema.meta().source,
                Severity::Error,
            ));
        }
        // A structured urlencoded field (object, or an array bottoming out at objects) under a
        // text media type has no wire representation: the form-explode serializer drops an
        // object's field name (`meta: {a:1}` → `a=1`) and throws on an array of objects — both
        // silent corruption on a type-correct call. `default_part_media == application/json`
        // (itself ref-cycle guarded) identifies the structured shapes, whose default media is
        // already JSON, so only an explicitly declared text media can misroute them. For such a
        // schema `content_payload_kind` returns Text exactly when the media essence is `text/*`,
        // so match the essence case-insensitively (media types are case-insensitive) without
        // re-parsing the value or re-walking the schema. Scope: urlencoded only — the multipart
        // analog is pre-existing.
        if !multipart
            && default_part_media(
                schema,
                media.oas_version,
                PartPosition::ByName,
                projector,
                &mut HashSet::new(),
            )
            .0 == "application/json"
            && let Some(values) = encoding.and_then(|encoding| encoding.content_type.as_ref())
        {
            let declares_text = values.iter().any(|value| {
                media_essence(value)
                    .to_ascii_lowercase()
                    .starts_with("text/")
            });
            if declares_text {
                sink.push(source_diagnostic(
                    "OASTS5108",
                    format!(
                        "form field '{name}' declares a text media type but its schema is an object; use application/json (or a *+json media type) for structured urlencoded values"
                    ),
                    &schema.meta().source,
                    Severity::Error,
                ));
            }
        }
    }
    if multipart {
        diagnose_multipart_headers(name, field.named.then_some(name), encoding, projector, sink);
        // A top-level part by name takes one payload for every media it admits; a part of array-modelled form data takes one per media.
        let framing = match field.position {
            PartPosition::ByName => FieldFraming::ByName,
            PartPosition::ByPosition => FieldFraming::PerMedia,
        };
        diagnose_nested_part(
            part_schema(schema, field.position, projector),
            encoding,
            (media.oas_version, framing),
            &format!("'{name}'"),
            nested,
            projector,
            sink,
        );
    }
}

/// Diagnoses the nesting a request part's Encoding Object declares (§4.15.2): `prefixEncoding` and `itemEncoding` that describe no part because the part does not nest (OASTS5116), a declared `boundary` on the nested media type, which the encoder replaces with its own (OASTS5117), and, at every nested level, the part headers a nested part never sends (OASTS5115) and the nesting of its own parts.
/// It follows the decisions `field_plan` takes for the part, so a part is diagnosed exactly as it is planned.
fn diagnose_nested_part(
    schema: &SchemaNode,
    encoding: Option<&EncodingObject>,
    part: (OasVersion, FieldFraming),
    label: &str,
    scope: NestedScope<'_>,
    projector: &PrimitiveDomainProjector<'_>,
    sink: &mut DiagnosticSink,
) {
    let (version, framing) = part;
    let (source, nested) = match nested_media(schema, encoding, version) {
        NestedMedia::Plain => {
            // A part declaring `style`, `explode` or `allowReserved` is styled text whose `contentType` is ignored, and a binary upload is the caller's bytes under every media type anyway.
            if encoding.is_some_and(EncodingObject::has_rfc6570_fields) {
                return;
            }
            let binary_upload = explicit_binary_upload(
                schema,
                PartPosition::ByPosition,
                projector,
                &mut HashSet::new(),
                &mut HashSet::new(),
            );
            report_caller_framed_boundary(
                encoding,
                (version, framing, binary_upload),
                label,
                "sender",
                sink,
            );
            if !binary_upload {
                let unframed =
                    unframed_multipart_media(schema, encoding, version, framing, projector);
                report_unframed_multipart(encoding, &unframed, label, sink);
            }
            return;
        }
        NestedMedia::Ignored(encoding, reason) => (encoding, Err(reason)),
        NestedMedia::Nests(encoding, nested) => (encoding, Ok(nested)),
    };
    if explicit_binary_upload(
        schema,
        PartPosition::ByPosition,
        projector,
        &mut HashSet::new(),
        &mut HashSet::new(),
    ) {
        report_ignored_nesting(source, NotNested::BinaryUpload, label, sink);
        report_caller_framed_boundary(
            Some(source),
            (version, framing, true),
            label,
            "sender",
            sink,
        );
        return;
    }
    let nested = match nested {
        Ok(nested) => nested,
        Err(reason) => {
            report_ignored_nesting(source, reason, label, sink);
            return;
        }
    };
    if crate::media::declares_parameter(&nested.full, "boundary") {
        push_once(
            sink,
            source_diagnostic(
                CODE_MULTIPART_BOUNDARY_IGNORED,
                format!(
                    "multipart part {label} declares a boundary parameter on its nested media type '{}', which is ignored: the multipart encoder sends the boundary its own bytes use",
                    nested.full
                ),
                &source.source,
                Severity::Warning,
            ),
        );
    }
    let form_data = nested.essence == "multipart/form-data";
    match positional_slots_of(&nested, projector, PositionalDirection::Request, true) {
        Ok(slots) => {
            if let Some(index) = unnamed_form_data_item(&slots, projector).filter(|_| form_data) {
                report_ignored_nesting(source, NotNested::UnnamedItem(index), label, sink);
                return;
            }
            // The slots all name a part here, so the parts are always planned; a part the top-level body never frames is never framed with its nested body either.
            if scope != NestedScope::Unframed {
                positional_parts_from(&nested, &slots, projector).inspect(|parts| {
                    diagnose_nested_inhabitance(
                        &nested,
                        parts,
                        label,
                        scope,
                        &source.source,
                        projector,
                        sink,
                    );
                });
            }
            for (index, slot) in slots.indexed() {
                if !form_data {
                    for skipped in part_headers(slot.encoding, projector).skipped {
                        push_once(
                            sink,
                            source_diagnostic(
                                CODE_PART_HEADER_NEVER_EMITTED,
                                format!(
                                    "multipart part header '{}' is never emitted: {}",
                                    skipped.name,
                                    skipped.skip.reason()
                                ),
                                &skipped.header.source,
                                Severity::Warning,
                            ),
                        );
                    }
                    diagnose_nested_part(
                        &slot.schema,
                        slot.encoding,
                        (version, FieldFraming::PerMedia),
                        &index.to_string(),
                        scope,
                        projector,
                        sink,
                    );
                } else {
                    let named = form_data_slot(slot, projector)
                        .expect("every slot of nested form data names a part, checked above");
                    let (encoding, _) =
                        form_data_slot_encoding(slot.encoding, &named.value, version, projector);
                    let label = match named.naming {
                        FormDataSlotNaming::Named(name) => format!("'{name}'"),
                        FormDataSlotNaming::Caller => index.to_string(),
                    };
                    diagnose_nested_part(
                        &named.value,
                        encoding.as_deref(),
                        (version, FieldFraming::PerMedia),
                        &label,
                        scope,
                        projector,
                        sink,
                    );
                }
            }
        }
        Err(reason) => match collect_form_properties(&nested.schema, projector) {
            Ok(properties) if form_data => {
                if scope != NestedScope::Unframed
                    && let Some((null, bound)) = required_null_field(
                        &form_fields(&nested, FieldFraming::PerMedia, projector),
                        projector,
                    )
                {
                    push_once(
                        sink,
                        source_diagnostic(
                            CODE_MULTIPART_BODY_UNSENDABLE,
                            format!(
                                "the nested 'multipart/form-data' body of multipart part {label} requires part '{}', {}, which {CLIENT_NEVER_SENDS}{}",
                                null.name,
                                bound.named_clause(),
                                scope.encode_tail(label)
                            ),
                            &source.source,
                            Severity::Warning,
                        ),
                    );
                }
                for property in properties {
                    let encoding = nested
                        .encodings
                        .iter()
                        .find(|(field, _)| field == property.name)
                        .map(|(_, encoding)| encoding);
                    diagnose_nested_part(
                        part_schema(&property.schema, PartPosition::ByName, projector),
                        encoding,
                        (version, FieldFraming::PerMedia),
                        &format!("'{}'", property.name),
                        scope,
                        projector,
                        sink,
                    );
                }
            }
            Ok(_) | Err(_) => {
                report_ignored_nesting(source, NotNested::Shape(reason), label, sink);
            }
        },
    }
}

/// Pushes a diagnostic unless the sink already holds it: a nested Encoding Object can describe several slots, and the rest schema several positions.
fn push_once(sink: &mut DiagnosticSink, diagnostic: Diagnostic) {
    if !sink.as_slice().contains(&diagnostic) {
        sink.push(diagnostic);
    }
}

/// Diagnoses array-modelled `multipart/form-data` (§4.14.5.3) slot by slot: an item schema that names no part (OASTS5106), by-name `encoding` and RFC 6570 fields on an array or object value, which are ignored (OASTS5118), and each named or caller-named part as a form field is diagnosed by name.
/// `stream` says the one slot is that of `multipart/form-data` streamed by its `itemSchema`, which the diagnostics name it by.
fn diagnose_array_form_data(
    media: &MediaType,
    slots: &PositionalSlots<'_>,
    stream: bool,
    nested: NestedScope<'_>,
    projector: &PrimitiveDomainProjector<'_>,
    deep_object: DeepObjectEncoding,
    sink: &mut DiagnosticSink,
) {
    for (name, encoding) in &media.encodings {
        let reason = if stream {
            "multipart/form-data streamed by itemSchema is encoded part by part, so only itemEncoding applies"
        } else {
            "array-modelled multipart/form-data is encoded by position, so only prefixEncoding and itemEncoding apply"
        };
        sink.push(source_diagnostic(
            CODE_ARRAY_FORM_DATA_ENCODING_IGNORED,
            format!(
                "encoding '{name}' on request body media '{}' is ignored: {reason}",
                media.full
            ),
            &encoding.source,
            Severity::Warning,
        ));
    }
    // Every slot past `prefixItems` takes the rest schema, so the rest schema is refused once, and a diagnostic of its value that several of those slots repeat is reported once.
    let mut slot_sink = DiagnosticSink::new();
    let mut rest_reported = false;
    for (index, slot) in slots.indexed() {
        let Some(named) = form_data_slot(slot, projector) else {
            if !(slot.from_rest && rest_reported) {
                rest_reported |= slot.from_rest;
                let message = if stream {
                    format!(
                        "OpenAPI 3.2 multipart/form-data streamed by itemSchema {}; the itemSchema of request body media '{}' is none of these",
                        stream_form_data_rule(FormDataNamer::Caller),
                        media.full
                    )
                } else if slot.from_rest {
                    format!(
                        "OpenAPI 3.2 array-modelled multipart/form-data {}; the item schema of the items from item {index} on is none of these",
                        array_form_data_rule(FormDataNamer::Caller, true)
                    )
                } else {
                    format!(
                        "OpenAPI 3.2 array-modelled multipart/form-data {}; item {index} is neither",
                        array_form_data_rule(FormDataNamer::Caller, false)
                    )
                };
                slot_sink.push(source_diagnostic(
                    CODE_FORM_SCHEMA_PROPERTIES,
                    message,
                    &media.source,
                    Severity::Error,
                ));
            }
            continue;
        };
        let (encoding, unstyled) =
            form_data_slot_encoding(slot.encoding, &named.value, media.oas_version, projector);
        let label = match named.naming {
            FormDataSlotNaming::Named(name) => name.to_owned(),
            FormDataSlotNaming::Caller if stream => "streamed item".to_owned(),
            FormDataSlotNaming::Caller => format!("item {index}"),
        };
        if let Some(source) = unstyled {
            let content_type = if slot
                .encoding
                .is_some_and(|encoding| encoding.content_type.is_some())
            {
                ", and so is its contentType"
            } else {
                ""
            };
            let sender = if stream {
                "a streamed part"
            } else {
                "a part encoded by position"
            };
            slot_sink.push(source_diagnostic(
                CODE_ARRAY_FORM_DATA_ENCODING_IGNORED,
                format!(
                    "style, explode and allowReserved on the multipart/form-data part '{label}' are ignored{content_type}: its value is an array or an object, which {sender} sends as JSON"
                ),
                source,
                Severity::Warning,
            ));
        }
        diagnose_form_field(
            &FormFieldDiagnosis {
                name: &label,
                schema: &named.value,
                encoding: encoding.as_deref(),
                named: matches!(named.naming, FormDataSlotNaming::Named(_)),
                position: PartPosition::ByPosition,
            },
            media,
            true,
            nested,
            projector,
            deep_object,
            &mut slot_sink,
        );
    }
    let mut reported: Vec<Diagnostic> = Vec::new();
    for diagnostic in slot_sink.as_slice() {
        if !reported.contains(diagnostic) {
            reported.push(diagnostic.clone());
        }
    }
    sink.extend(reported);
}

/// Diagnoses the positional Encoding Objects of a request body media type: the part headers of a body encoded by position that are never sent (OASTS5115), or, on a body that is not encoded by position, the positional Encoding Objects themselves (OASTS5116).
/// Array-modelled `multipart/form-data` parts are form-data parts, whose headers `diagnose_form_media` checks.
fn diagnose_positional_media(
    media: &MediaType,
    plan: Option<&BodyPlan>,
    checks: MemberChecks,
    projector: &PrimitiveDomainProjector<'_>,
    sink: &mut DiagnosticSink,
) {
    // The single slot of a multipart stream sends its part headers and nests as a rest slot does.
    if let Some(slot) = stream_slot(media) {
        if media.essence != "multipart/form-data" {
            let slots = PositionalSlots {
                prefix: Vec::new(),
                rest: Some(slot),
            };
            diagnose_positional_parts(
                media,
                &slots,
                |_| STREAM_PART_LABEL.to_owned(),
                NestedScope::Unframed,
                projector,
                sink,
            );
        }
        return;
    }
    let (Some((fields, verb)), Some(decision)) = (
        positional_fields(media),
        positional_decision(media, projector, PositionalDirection::Request),
    ) else {
        return;
    };
    let slots = match decision {
        Ok(slots) => slots,
        Err(reason) => {
            let reason = reason.reason(PositionalDirection::Request);
            sink.push(source_diagnostic(
                CODE_POSITIONAL_ENCODING_IGNORED,
                format!(
                    "{fields} on request body media '{}' {verb} ignored: {reason}",
                    media.full
                ),
                &media.source,
                Severity::Warning,
            ));
            return;
        }
    };
    if media.essence == "multipart/form-data" {
        return;
    }
    diagnose_positional_parts(
        media,
        &slots,
        |index| index.to_string(),
        plan.map_or(NestedScope::Unframed, |plan| {
            NestedScope::of(media, plan, checks)
        }),
        projector,
        sink,
    );
}

/// Diagnoses the parts of a multipart body other than `multipart/form-data` encoded by position or streamed: the part headers they never send (OASTS5115), and their nesting, each part named in a diagnostic by `label` of its index.
fn diagnose_positional_parts(
    media: &MediaType,
    slots: &PositionalSlots<'_>,
    label: impl Fn(usize) -> String,
    nested: NestedScope<'_>,
    projector: &PrimitiveDomainProjector<'_>,
    sink: &mut DiagnosticSink,
) {
    // `itemEncoding` can describe several slots, so each Encoding Object is diagnosed once.
    let mut diagnosed = Vec::new();
    for slot in slots.prefix.iter().chain(&slots.rest) {
        let Some(encoding) = slot.encoding else {
            continue;
        };
        if diagnosed.iter().any(|seen| std::ptr::eq(*seen, encoding)) {
            continue;
        }
        diagnosed.push(encoding);
        for skipped in part_headers(Some(encoding), projector).skipped {
            sink.push(source_diagnostic(
                CODE_PART_HEADER_NEVER_EMITTED,
                format!(
                    "multipart part header '{}' is never emitted: {}",
                    skipped.name,
                    skipped.skip.reason()
                ),
                &skipped.header.source,
                Severity::Warning,
            ));
        }
    }
    for (index, slot) in slots.indexed() {
        diagnose_nested_part(
            &slot.schema,
            slot.encoding,
            (media.oas_version, FieldFraming::PerMedia),
            &label(index),
            nested,
            projector,
            sink,
        );
    }
}

/// The positional Encoding Object fields a media type declares, as a diagnostic names them, and the verb that agrees with them, or `None` when it declares none.
fn positional_fields(media: &MediaType) -> Option<(&'static str, &'static str)> {
    match (
        media.prefix_encodings.is_empty(),
        media.item_encoding.is_none(),
    ) {
        (false, false) => Some(("prefixEncoding and itemEncoding", "are")),
        (false, true) => Some(("prefixEncoding", "is")),
        (true, false) => Some(("itemEncoding", "is")),
        (true, true) => None,
    }
}

/// Reports `prefixEncoding` and `itemEncoding` on an OpenAPI 3.2 multipart response that is not decoded by position (OASTS5116), with the first reason that applies: the reasons a request body shares, or the `x-oasts-streaming` mark, which makes a response a byte stream after it is classified.
/// Array-modelled `multipart/form-data` whose item names no part is left to OASTS5207, which already says it is decoded by name instead.
fn diagnose_positional_response_media(
    media: &MediaType,
    projector: &PrimitiveDomainProjector<'_>,
    sink: &mut DiagnosticSink,
) {
    let (Some((fields, verb)), Some(decision)) = (
        positional_fields(media),
        positional_decision(media, projector, PositionalDirection::Response),
    ) else {
        return;
    };
    let reason = match decision {
        Err(reason) => reason,
        Ok(_) if media_stream_kind(media).is_some() => NotPositional::Streamed,
        Ok(_) => return,
    };
    sink.push(source_diagnostic(
        CODE_POSITIONAL_ENCODING_IGNORED,
        format!(
            "{fields} on response media '{}' {verb} ignored: {}",
            media.full,
            reason.reason(PositionalDirection::Response)
        ),
        &media.source,
        Severity::Warning,
    ));
}

/// Reports each by-name `encoding` entry on an OpenAPI 3.2 array-modelled `multipart/form-data` response decoded by position (OASTS5118): its parts are described by `prefixEncoding` and `itemEncoding`, so a by-name entry describes none.
/// A response decoded by name instead (OASTS5207) or read as a byte stream is left alone, since by name the entries still apply and a stream decodes no part.
/// `multipart/form-data` streamed by its `itemSchema` is diagnosed the same way, unless its item names no part (OASTS5202).
fn diagnose_array_form_data_response(
    media: &MediaType,
    projector: &PrimitiveDomainProjector<'_>,
    sink: &mut DiagnosticSink,
) {
    let reason = if stream_slot(media).is_some() {
        if media.essence != "multipart/form-data" || projector.multipart_stream_names_no_part(media)
        {
            return;
        }
        "multipart/form-data streamed by itemSchema is decoded part by part, so only itemEncoding applies"
    } else if media_stream_kind(media).is_some()
        || projector.multipart_layout(media) != MultipartLayout::Positional
    {
        return;
    } else {
        "array-modelled multipart/form-data is decoded by position, so only prefixEncoding and itemEncoding apply"
    };
    for (name, encoding) in &media.encodings {
        sink.push(source_diagnostic(
            CODE_ARRAY_FORM_DATA_ENCODING_IGNORED,
            format!(
                "encoding '{name}' on response media '{}' is ignored: {reason}",
                media.full
            ),
            &encoding.source,
            Severity::Warning,
        ));
    }
}

fn form_properties_diagnostic(media: &MediaType, error: FormPropertiesError) -> Diagnostic {
    match error {
        // A warning, not an error: the document is valid OpenAPI — `schema` is an optional field of
        // the Media Type Object — so refusing would reject a document that is merely underspecified.
        // It still has to be said: a form encoder that comes out of it carries no fields and
        // therefore sends an empty body.
        FormPropertiesError::Unconstrained => source_diagnostic(
            CODE_FORM_SCHEMA_UNCONSTRAINED,
            format!(
                "request media '{}' declares no schema properties, so its encoder carries no fields and sends an empty body",
                media.essence
            ),
            &media.source,
            Severity::Warning,
        ),
        FormPropertiesError::NotObject => source_diagnostic(
            CODE_FORM_SCHEMA_PROPERTIES,
            format!(
                "request media '{}' schema declares no object properties to correlate with encoded field names",
                media.essence
            ),
            &media.source,
            Severity::Error,
        ),
    }
}

/// The one diagnostic of a multipart request body other than `multipart/form-data` that oasts sends as the caller's bytes, a range or a body marked `x-oasts-streaming` included.
/// A warning, since the bytes are sent whatever the schema says, except for a constrained schema that admits an array, which stays refused (OASTS5106): its items read as parts in order, which oasts frames only for an OpenAPI 3.2 concrete media type with an array schema.
fn unframed_multipart_diagnostic(
    media: &MediaType,
    projector: &PrimitiveDomainProjector<'_>,
) -> Diagnostic {
    let (code, severity, reason) = match collect_form_properties(&media.schema, projector) {
        Ok(_) => (
            CODE_FORM_SCHEMA_UNCONSTRAINED,
            Severity::Warning,
            "declares an object schema, whose properties oasts frames as parts only for multipart/form-data, so oasts sends the caller's bytes as the body",
        ),
        Err(FormPropertiesError::Unconstrained) => (
            CODE_FORM_SCHEMA_UNCONSTRAINED,
            Severity::Warning,
            "declares no schema, or one that constrains nothing, so oasts frames no parts and sends the caller's bytes as the body",
        ),
        Err(FormPropertiesError::NotObject) if matches!(projector.project(&media.schema), Projection::Known(domain) if domain.contains(Domain::ARRAY)) => {
            (
                CODE_FORM_SCHEMA_PROPERTIES,
                Severity::Error,
                "declares a schema that admits an array, whose items oasts frames as parts only for an OpenAPI 3.2 array schema on a concrete media type not marked x-oasts-streaming, so the body is refused rather than sent as the caller's bytes",
            )
        }
        Err(FormPropertiesError::NotObject) => (
            CODE_FORM_SCHEMA_UNCONSTRAINED,
            Severity::Warning,
            "declares a schema that is neither an object schema nor an array schema, so oasts frames no parts and sends the caller's bytes as the body",
        ),
    };
    source_diagnostic(
        code,
        format!("request media '{}' {reason}", media.essence),
        &media.source,
        severity,
    )
}

fn contains_control(value: &str) -> bool {
    value
        .chars()
        .any(|character| character <= '\u{1f}' || character == '\u{7f}')
}

/// Diagnoses the part headers a form-data field declares. `disposition_name` is the part name the encoder writes into Content-Disposition, which a declared Content-Disposition must admit; a caller-named part has none until call time, so its declared Content-Disposition is not checked.
fn diagnose_multipart_headers(
    field_name: &str,
    disposition_name: Option<&str>,
    encoding: Option<&EncodingObject>,
    projector: &PrimitiveDomainProjector<'_>,
    sink: &mut DiagnosticSink,
) {
    let Some(encoding) = encoding else {
        return;
    };
    for (header_name, header) in &encoding.headers {
        let lower = header_name.to_ascii_lowercase();
        match lower.as_str() {
            "content-type" => {}
            "content-disposition" => {
                let Some(disposition_name) = disposition_name else {
                    continue;
                };
                let canonical = canonical_content_disposition(disposition_name);
                if schema_admits_string(&header.schema, &canonical, projector, &mut HashSet::new())
                    != Some(true)
                {
                    sink.push(source_diagnostic(
                        "OASTS5103",
                        format!(
                            "declared Content-Disposition for field '{field_name}' does not admit the encoder-owned value"
                        ),
                        &header.source,
                        Severity::Error,
                    ));
                }
            }
            "content-transfer-encoding" => {
                if finite_string_values(&header.schema, projector).is_some_and(|values| {
                    values.is_empty() || values.iter().any(|value| !admitted_cte(value))
                }) {
                    sink.push(source_diagnostic(
                        "OASTS5102",
                        format!(
                            "declared Content-Transfer-Encoding for field '{field_name}' includes a value other than 7bit, 8bit, or binary and is never emitted"
                        ),
                        &header.source,
                        Severity::Warning,
                    ));
                }
            }
            _ => sink.push(source_diagnostic(
                "OASTS5104",
                format!(
                    "multipart field '{field_name}' declares header '{header_name}', but it is never emitted because RFC 7578 §4.8 permits only Content-Disposition, Content-Type, and Content-Transfer-Encoding part headers"
                ),
                &header.source,
                Severity::Warning,
            )),
        }
    }
}

fn admitted_cte(value: &str) -> bool {
    ["7bit", "8bit", "binary"]
        .iter()
        .any(|admitted| value.eq_ignore_ascii_case(admitted))
}

fn canonical_content_disposition(field_name: &str) -> String {
    let escaped = field_name.replace('\\', "\\\\").replace('"', "\\\"");
    format!("form-data; name=\"{escaped}\"")
}

/// Whether a header schema admits the string `value`, or `None` when that cannot be told, as for a `$ref` that does not resolve.
/// The caller seeds `path`; a branch referring back to a schema the walk is inside counts as an unresolvable ref (`PrimitiveDomainProjector::walk_resolved`).
fn schema_admits_string(
    schema: &SchemaNode,
    value: &str,
    projector: &PrimitiveDomainProjector<'_>,
    path: &mut HashSet<usize>,
) -> Option<bool> {
    projector.walk_resolved(schema, path, std::convert::identity, |resolved, path| {
        resolved_admits_string(resolved?, value, projector, path)
    })
}

fn resolved_admits_string(
    schema: &SchemaNode,
    value: &str,
    projector: &PrimitiveDomainProjector<'_>,
    path: &mut HashSet<usize>,
) -> Option<bool> {
    match schema {
        SchemaNode::Primitive {
            ty: PrimitiveType::String,
            enum_values,
            const_value,
            ..
        } => Some(string_constraints_admit(
            enum_values.as_deref(),
            const_value.as_ref(),
            value,
        )),
        SchemaNode::Finite {
            enum_values,
            const_value,
            ..
        } => Some(string_constraints_admit(
            enum_values.as_deref(),
            const_value.as_ref(),
            value,
        )),
        SchemaNode::Any { .. } => Some(true),
        SchemaNode::Never { .. }
        | SchemaNode::Primitive { .. }
        | SchemaNode::Object { .. }
        | SchemaNode::Array { .. }
        | SchemaNode::Tuple { .. } => Some(false),
        SchemaNode::AnyOf { branches, .. } | SchemaNode::OneOf { branches, .. } => branches
            .iter()
            .map(|branch| schema_admits_string(branch, value, projector, path))
            .try_fold(false, |admitted, branch| {
                branch.map(|branch| admitted || branch)
            }),
        SchemaNode::AllOf { branches, .. } => branches
            .iter()
            .map(|branch| schema_admits_string(branch, value, projector, path))
            .try_fold(true, |admitted, branch| {
                branch.map(|branch| admitted && branch)
            }),
        SchemaNode::Ref { .. } | SchemaNode::Unknown { .. } => None,
    }
}

fn string_constraints_admit(
    enum_values: Option<&[Value]>,
    const_value: Option<&Value>,
    target: &str,
) -> bool {
    const_value.is_none_or(|value| value.as_str() == Some(target))
        && enum_values
            .is_none_or(|values| values.iter().any(|value| value.as_str() == Some(target)))
}

fn finite_string_values(
    schema: &SchemaNode,
    projector: &PrimitiveDomainProjector<'_>,
) -> Option<Vec<String>> {
    let schema = projector.resolve_schema(schema)?;
    let (enum_values, const_value) = match schema {
        SchemaNode::Primitive {
            ty: PrimitiveType::String,
            enum_values,
            const_value,
            ..
        }
        | SchemaNode::Finite {
            enum_values,
            const_value,
            ..
        } => (enum_values.as_deref(), const_value.as_ref()),
        _ => return None,
    };
    if enum_values.is_none() && const_value.is_none() {
        return None;
    }
    let mut values = enum_values
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect::<BTreeSet<_>>();
    if let Some(value) = const_value {
        let Some(value) = value.as_str() else {
            return Some(Vec::new());
        };
        if enum_values.is_some() {
            values.retain(|candidate| candidate == value);
        } else {
            values.insert(value.to_owned());
        }
    }
    Some(values.into_iter().collect())
}

fn diagnose_request_media(
    media_types: &[MediaType],
    projector: &PrimitiveDomainProjector<'_>,
    sink: &mut DiagnosticSink,
) {
    for media in media_types {
        // XML needing structural mapping is refused before the streaming mark is read, so the
        // vendor extension cannot launder a media class this compiler already rejects into an
        // opaque byte stream. The response classifier applies the same precedence.
        if xml_requires_structural_mapping(media, projector) {
            sink.push(source_diagnostic(
                "OASTS5201",
                format!(
                    "request body media '{}' is XML, which Oasts does not support",
                    media.essence
                ),
                &media.source,
                Severity::Error,
            ));
        } else if matches!(media.sequence, Some(Sequence::Multipart)) {
            // A multipart stream is framed by the encoder with a boundary of its own, so a declared one is ignored, as for a buffered multipart body.
            if crate::media::declares_parameter(&media.full, "boundary") {
                sink.push(multipart_boundary_ignored(media));
            }
        } else if media_stream_kind(media).is_some() {
            // A streaming request body is carried, not classified further: the string-projection
            // rule below is about converting a typed value to text, and a stream has no value to
            // convert. Reaching that rule would refuse a perfectly sendable byte stream over the
            // shape of a schema nothing ever reads.
        } else if crate::media::declares_parameter(&media.full, "boundary")
            && (media.essence == "multipart/form-data"
                || positional_slots(media, projector).is_some())
        {
            sink.push(multipart_boundary_ignored(media));
        } else if media.essence.starts_with("text/")
            && !is_json(&media.essence)
            && media.schema_present
            && projection_excludes_string(projector.project(&media.schema))
        {
            sink.push(source_diagnostic(
                "OASTS5203",
                format!(
                    "top-level text request media '{}' requires a schema whose primitive projection contains string",
                    media.essence
                ),
                &media.source,
                Severity::Error,
            ));
        }
    }
}

fn multipart_boundary_ignored(media: &MediaType) -> Diagnostic {
    source_diagnostic(
        CODE_MULTIPART_BOUNDARY_IGNORED,
        format!(
            "request body media '{}' declares a boundary parameter, which is ignored: the multipart encoder sends the boundary its own bytes use",
            media.full
        ),
        &media.source,
        Severity::Warning,
    )
}

fn projection_excludes_string(projection: Projection) -> bool {
    matches!(projection, Projection::Known(domain) if !domain.contains(Domain::STRING))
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

fn response_sort_key(status: &ResponseStatus) -> (u8, u16) {
    match status {
        ResponseStatus::Exact(value) => (0, value.parse().unwrap_or(u16::MAX)),
        ResponseStatus::Range(value) => (
            1,
            value
                .as_bytes()
                .first()
                .map_or(u16::MAX, |digit| u16::from(*digit)),
        ),
        ResponseStatus::Default => (2, 0),
    }
}

/// Whether a response header's declared value is an opaque wire string rather than its typed schema.
/// A content-sourced header whose media type is not JSON-family (`application/json`, `text/json`,
/// or a `+json` structured suffix) transmits a caller-parsed string on the wire, so both the emitted
/// header type and its validator treat it as a bare `string`; JSON-family and schema+style headers
/// keep their schema.
pub(crate) fn response_header_is_opaque_string(header: &crate::ir::ResponseHeader) -> bool {
    header
        .content_media_type
        .as_deref()
        .is_some_and(|media| !is_json(media))
}

fn build_accept<'a>(
    declared: impl IntoIterator<Item = (&'a str, MediaRangeKind)>,
) -> Option<String> {
    let mut concrete = BTreeSet::new();
    let mut typed_ranges = BTreeSet::new();
    let mut any = false;
    // Classify by the parsed range kind, never by probing the full string: a parameterized range
    // (`text/*; q=0.5`) carries the `*` mid-string, so `ends_with("/*")` would miss it and stamp it
    // into the concrete set.
    for (media, kind) in declared {
        match kind {
            MediaRangeKind::Any => any = true,
            MediaRangeKind::TypeRange => {
                typed_ranges.insert(media);
            }
            MediaRangeKind::Concrete => {
                concrete.insert(media);
            }
        }
    }
    let values = concrete
        .into_iter()
        .chain(typed_ranges)
        .chain(any.then_some("*/*"))
        .collect::<Vec<_>>();
    (!values.is_empty()).then(|| values.join(", "))
}

fn credential_headers(security: &[SecurityRequirement], ir: &Ir) -> Vec<String> {
    let mut headers = BTreeSet::from(["authorization".to_owned()]);
    for (scheme_name, _) in security.iter().flatten() {
        if let Some(scheme) = ir
            .security_schemes
            .iter()
            .find(|scheme| &scheme.name == scheme_name)
            && let SecKind::ApiKey {
                location: ParamLocation::Header,
                name,
            } = &scheme.kind
        {
            headers.insert(name.to_ascii_lowercase());
        }
    }
    headers.into_iter().collect()
}

fn meta_source(schema: &SchemaNode) -> &SourceRef {
    &schema.meta().source
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Domain(u8);

impl Domain {
    const STRING: Self = Self(1 << 0);
    const NUMBER: Self = Self(1 << 1);
    const BOOLEAN: Self = Self(1 << 2);
    const NULL: Self = Self(1 << 3);
    const ARRAY: Self = Self(1 << 4);
    const OBJECT: Self = Self(1 << 5);
    const EMPTY: Self = Self(0);
    const FULL: Self = Self((1 << 6) - 1);

    const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    const fn intersect(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Projection {
    Known(Domain),
    Unsupported,
}

pub(crate) struct PrimitiveDomainProjector<'ir> {
    schemas: &'ir [crate::ir::NamedSchema],
    indices: HashMap<(&'ir str, &'ir str), usize>,
    domains: Vec<Projection>,
}

impl MultipartItemChecks for PrimitiveDomainProjector<'_> {
    fn multipart_item_checked(&self, media: &MediaType) -> bool {
        stream_item_checked(media, self).unwrap_or(false)
    }
}

/// Whether each part of an OpenAPI 3.2 multipart stream is checked (`MultipartItemChecks`), or `None` for a media type that is no such stream or a form-data stream whose item names no part, which nothing decodes.
fn stream_item_checked(
    media: &MediaType,
    projector: &PrimitiveDomainProjector<'_>,
) -> Option<bool> {
    let admitted = stream_part_media(media, projector)?;
    Some(
        admitted
            .iter()
            .all(|essence| is_json(essence) || essence.starts_with("text/")),
    )
}

/// The essence of every media type a part of an OpenAPI 3.2 multipart stream may carry: its Encoding Object's declared `contentType` list, or else the default part media of its value, or `None` for a media type that is no such stream or a form-data stream whose item names no part.
/// A declared value that does not parse admits no media type oasts can read, and is left out.
fn stream_part_media(
    media: &MediaType,
    projector: &PrimitiveDomainProjector<'_>,
) -> Option<Vec<String>> {
    let slot = stream_slot(media)?;
    // A part of `multipart/form-data` carries its item's single property, whose Encoding Object's `contentType` its RFC 6570 fields make ignored, as `positional_response_part` plans it.
    let (value, encoding) = if media.essence == "multipart/form-data" {
        let named = form_data_slot(&slot, projector)?;
        let encoding = slot
            .encoding
            .filter(|encoding| !encoding.has_rfc6570_fields());
        (named.value, encoding)
    } else {
        (slot.schema, slot.encoding)
    };
    let essence_of = |value: &str| {
        crate::media::canonical_encoding_content_type(value)
            .map(|parsed| media_essence(&parsed.full).to_owned())
    };
    Some(
        match encoding.and_then(|encoding| encoding.content_type.as_deref()) {
            Some(declared) => declared
                .iter()
                .map(|value| essence_of(value).unwrap_or_default())
                .collect(),
            None => vec![
                essence_of(
                    default_part_media(
                        &value,
                        media.oas_version,
                        PartPosition::ByPosition,
                        projector,
                        &mut HashSet::new(),
                    )
                    .0,
                )
                .unwrap_or_default(),
            ],
        },
    )
}

/// Whether a part received under each of the `admitted` essences decodes as that media type writes it: a JSON part as JSON and a `text/*` part as text, under the part's one payload or, for a part decoded by the media it arrives under, under the payload of the listed media each essence names.
/// No other payload is answered yes, since a checked part, the only one asked about, admits no byte media and so is never planned as bytes, and an unconstrained item reaches no transform.
fn decodes_as_written(shape: &MultipartResponseShape, admitted: &[String]) -> bool {
    let as_written = |payload: PayloadKind, essence: &str| {
        if is_json(essence) {
            payload == PayloadKind::Json
        } else {
            payload == PayloadKind::Text && essence.starts_with("text/")
        }
    };
    match shape.payload {
        MultipartResponsePayload::Selected => shape
            .selected
            .iter()
            .all(|(media, payload)| as_written(*payload, media_essence(media))),
        MultipartResponsePayload::Json => admitted
            .iter()
            .all(|essence| as_written(PayloadKind::Json, essence)),
        MultipartResponsePayload::Text => admitted
            .iter()
            .all(|essence| as_written(PayloadKind::Text, essence)),
        MultipartResponsePayload::Binary | MultipartResponsePayload::Wire => false,
    }
}

impl ResponseMediaProjector for PrimitiveDomainProjector<'_> {
    fn multipart_stream_names_no_part(&self, media: &MediaType) -> bool {
        media.essence == "multipart/form-data"
            && stream_slot(media).is_some_and(|slot| form_data_slot(&slot, self).is_none())
    }

    fn multipart_layout(&self, media: &MediaType) -> MultipartLayout {
        let Some(decision) = positional_decision(media, self, PositionalDirection::Response) else {
            return MultipartLayout::NotPositional;
        };
        match decision {
            Ok(slots) => {
                let unnamed = (media.essence == "multipart/form-data")
                    .then(|| {
                        slots
                            .indexed()
                            .find(|(_, slot)| form_data_slot(slot, self).is_none())
                    })
                    .flatten();
                match unnamed {
                    Some((index, slot)) => MultipartLayout::UnnamedFormDataItem {
                        index,
                        rest: slot.from_rest,
                    },
                    None => MultipartLayout::Positional,
                }
            }
            Err(
                NotPositional::FormDataUnconstrained
                | NotPositional::Unconstrained
                | NotPositional::NotArray
                | NotPositional::Composed,
            ) => MultipartLayout::NotArray,
            Err(NotPositional::Range | NotPositional::Streamed) => MultipartLayout::NotPositional,
        }
    }

    fn response_schema_projection(&self, schema: &SchemaNode) -> ResponseSchemaProjection {
        match self.project(schema) {
            Projection::Known(domain)
                if domain_is_required_with_optional_null(domain, Domain::STRING) =>
            {
                ResponseSchemaProjection::StringWithOptionalNull
            }
            Projection::Known(domain) if domain.contains(Domain::STRING) => {
                ResponseSchemaProjection::IncludesString
            }
            Projection::Known(_) => ResponseSchemaProjection::ExcludesString,
            Projection::Unsupported => ResponseSchemaProjection::Unsupported,
        }
    }
}

impl<'ir> PrimitiveDomainProjector<'ir> {
    pub(crate) fn new(ir: &'ir Ir) -> Self {
        let schemas = ir.schemas.as_slice();
        if schemas.is_empty() {
            return Self {
                schemas,
                indices: HashMap::new(),
                domains: Vec::new(),
            };
        }
        let mut indices = HashMap::with_capacity(schemas.len());
        for (index, schema) in schemas.iter().enumerate() {
            indices.insert(
                (
                    schema.source.source_id.as_str(),
                    schema.source.json_pointer.as_str(),
                ),
                index,
            );
        }

        let mut reverse_offsets = vec![0; schemas.len() + 1];
        let mut dependencies = Vec::new();
        for schema in schemas {
            dependencies.clear();
            collect_projection_dependencies(&schema.schema, &indices, &mut dependencies);
            dependencies.sort_unstable();
            dependencies.dedup();
            for &dependency in &dependencies {
                reverse_offsets[dependency + 1] += 1;
            }
        }
        for index in 1..reverse_offsets.len() {
            reverse_offsets[index] += reverse_offsets[index - 1];
        }
        let mut reverse_dependencies = vec![0; reverse_offsets[schemas.len()]];
        let mut cursors = reverse_offsets[..schemas.len()].to_vec();
        for (source, schema) in schemas.iter().enumerate() {
            dependencies.clear();
            collect_projection_dependencies(&schema.schema, &indices, &mut dependencies);
            dependencies.sort_unstable();
            dependencies.dedup();
            for &dependency in &dependencies {
                reverse_dependencies[cursors[dependency]] = source;
                cursors[dependency] += 1;
            }
        }
        drop(cursors);
        drop(dependencies);

        // Starting every component at FULL and only propagating changes preserves the previous
        // greatest-fixed-point behavior for recursive schemas. A pure ref cycle stays FULL, while
        // changes introduced by a dependency propagate to every affected schema.
        let mut domains = vec![Projection::Known(Domain::FULL); schemas.len()];
        let mut queue = (0..schemas.len()).collect::<VecDeque<_>>();
        let mut queued = vec![true; schemas.len()];
        while let Some(index) = queue.pop_front() {
            queued[index] = false;
            let next = project_schema(&schemas[index].schema, &indices, &domains);
            if next == domains[index] {
                continue;
            }
            domains[index] = next;
            for &dependent in
                &reverse_dependencies[reverse_offsets[index]..reverse_offsets[index + 1]]
            {
                if !queued[dependent] {
                    queue.push_back(dependent);
                    queued[dependent] = true;
                }
            }
        }

        Self {
            schemas,
            indices,
            domains,
        }
    }

    fn project(&self, schema: &SchemaNode) -> Projection {
        project_schema(schema, &self.indices, &self.domains)
    }

    /// Whether a schema projected to null alone is plainly null, and so admits null: through `$ref`s and single-branch `allOf`s, which pass the values of their target or branch through unless `nullable` adds null, down to a type, `enum` or `const`, which the projection reads exactly, with no applicator on the way that the projection does not read.
    fn plainly_null(&self, schema: &SchemaNode, seen: &mut HashSet<usize>) -> bool {
        let meta = schema.meta();
        meta.validation_applicators.is_none()
            && meta.rejected_validation_keywords.is_empty()
            && match schema {
                SchemaNode::Ref { target, .. } => {
                    !meta.nullable
                        && schema_index(&self.indices, &target.source_id, &target.json_pointer)
                            .filter(|index| seen.insert(*index))
                            .and_then(|index| self.schemas.get(index))
                            .is_some_and(|named| self.plainly_null(&named.schema, seen))
                }
                SchemaNode::AllOf { branches, .. } => {
                    !meta.nullable
                        && matches!(branches.as_slice(), [branch] if self.plainly_null(branch, seen))
                }
                SchemaNode::Primitive { .. } | SchemaNode::Finite { .. } => true,
                _ => false,
            }
    }

    /// Whether the value may be an array or an object: true unless the schema is proven to admit only scalars, so a schema the projection cannot read counts as one that may.
    pub(crate) fn may_admit_collection(&self, schema: &SchemaNode) -> bool {
        !matches!(
            self.project(schema),
            Projection::Known(domain)
                if !domain.contains(Domain::ARRAY) && !domain.contains(Domain::OBJECT)
        )
    }

    pub(crate) fn admits_collection(&self, schema: &SchemaNode) -> bool {
        matches!(
            self.project(schema),
            Projection::Known(domain)
                if domain.contains(Domain::ARRAY) || domain.contains(Domain::OBJECT)
        )
    }

    pub(crate) fn resolve_schema<'schema>(
        &'schema self,
        schema: &'schema SchemaNode,
    ) -> Option<&'schema SchemaNode>
    where
        'ir: 'schema,
    {
        let mut current = schema;
        let mut seen = HashSet::new();
        while let SchemaNode::Ref { target, .. } = current {
            let index = schema_index(&self.indices, &target.source_id, &target.json_pointer)?;
            if !seen.insert(index) {
                return None;
            }
            current = &self.schemas.get(index)?.schema;
        }
        Some(current)
    }

    /// Runs `walk` on what `resolve_schema` gives for `schema`, for a walk that recurses into the resolved schema's composition branches.
    /// `path` holds the ref targets the walk is inside, each as `key` makes it from the target's schema index together with whatever else the walk's result depends on: a branch that refers back to one of them, as in `S: {allOf: [{$ref: S}]}`, starts a fresh ref chain whose cycle `resolve_schema`'s per-call seen-set cannot see, so without `path` the walk recurses until the stack overflows and aborts the host process (an uncatchable SIGABRT through napi).
    /// A chain that reaches a key already on `path` gives `walk` `None`, as an unresolvable ref does, so the walk ends in its `Ref` arm; the keys the chain entered leave `path` once `walk` returns, so a schema reached twice without a cycle, such as both branches of `allOf: [{$ref: A}, {$ref: A}]`, is walked both times.
    fn walk_resolved<'schema, K: Eq + std::hash::Hash, R>(
        &'schema self,
        schema: &'schema SchemaNode,
        path: &mut HashSet<K>,
        key: impl Fn(usize) -> K,
        walk: impl FnOnce(Option<&'schema SchemaNode>, &mut HashSet<K>) -> R,
    ) -> R
    where
        'ir: 'schema,
    {
        let mut entered = 0;
        let mut cyclic = false;
        for index in self.ref_chain(schema) {
            if !path.insert(key(index)) {
                cyclic = true;
                break;
            }
            entered += 1;
        }
        let resolved = if cyclic {
            None
        } else {
            self.resolve_schema(schema)
        };
        let walked = walk(resolved, path);
        for index in self.ref_chain(schema).take(entered) {
            path.remove(&key(index));
        }
        walked
    }

    /// The schema indices a chain of `$ref`s starting at `schema` passes through, in order, ending before a target that does not resolve; a chain that cycles repeats forever, so the caller bounds it.
    fn ref_chain<'schema>(&'schema self, schema: &'schema SchemaNode) -> impl Iterator<Item = usize>
    where
        'ir: 'schema,
    {
        let mut current = Some(schema);
        std::iter::from_fn(move || {
            let SchemaNode::Ref { target, .. } = current? else {
                return None;
            };
            let index = schema_index(&self.indices, &target.source_id, &target.json_pointer)?;
            current = self.schemas.get(index).map(|named| &named.schema);
            Some(index)
        })
    }
}

fn schema_index(
    indices: &HashMap<(&str, &str), usize>,
    source_id: &str,
    json_pointer: &str,
) -> Option<usize> {
    indices.get(&(source_id, json_pointer)).copied()
}

fn collect_projection_dependencies(
    schema: &SchemaNode,
    indices: &HashMap<(&str, &str), usize>,
    dependencies: &mut Vec<usize>,
) {
    match schema {
        SchemaNode::Ref { target, .. } => {
            if let Some(index) = schema_index(indices, &target.source_id, &target.json_pointer) {
                dependencies.push(index);
            }
        }
        SchemaNode::AllOf { branches, .. }
        | SchemaNode::OneOf { branches, .. }
        | SchemaNode::AnyOf { branches, .. } => {
            for branch in branches {
                collect_projection_dependencies(branch, indices, dependencies);
            }
        }
        SchemaNode::Primitive { .. }
        | SchemaNode::Finite { .. }
        | SchemaNode::Object { .. }
        | SchemaNode::Array { .. }
        | SchemaNode::Tuple { .. }
        | SchemaNode::Any { .. }
        | SchemaNode::Never { .. }
        | SchemaNode::Unknown { .. } => {}
    }
}

fn project_schema(
    schema: &SchemaNode,
    indices: &HashMap<(&str, &str), usize>,
    domains: &[Projection],
) -> Projection {
    let (base, apply_nullable) = match schema {
        SchemaNode::Ref { target, .. } => (
            schema_index(indices, &target.source_id, &target.json_pointer)
                .and_then(|index| domains.get(index).copied())
                .unwrap_or(Projection::Unsupported),
            true,
        ),
        SchemaNode::Primitive {
            ty,
            enum_values,
            const_value,
            ..
        } => {
            let mut declared = match ty {
                PrimitiveType::String => Domain::STRING,
                PrimitiveType::Number | PrimitiveType::Integer => Domain::NUMBER,
                PrimitiveType::Boolean => Domain::BOOLEAN,
                PrimitiveType::Null => Domain::NULL,
            };
            if schema.meta().nullable {
                declared = declared.union(Domain::NULL);
            }
            (
                finite_projection(enum_values.as_deref(), const_value.as_ref())
                    .map_or(Projection::Known(declared), |finite| {
                        intersect_projection(Projection::Known(declared), finite)
                    }),
                false,
            )
        }
        SchemaNode::Finite {
            enum_values,
            const_value,
            ..
        } => (
            finite_projection(enum_values.as_deref(), const_value.as_ref())
                .unwrap_or(Projection::Known(Domain::FULL)),
            false,
        ),
        SchemaNode::Object { .. } => (Projection::Known(Domain::OBJECT), true),
        SchemaNode::Array { .. } | SchemaNode::Tuple { .. } => {
            (Projection::Known(Domain::ARRAY), true)
        }
        SchemaNode::AllOf { branches, .. } => (
            branches
                .iter()
                .map(|branch| project_schema(branch, indices, domains))
                .reduce(intersect_projection)
                .unwrap_or(Projection::Known(Domain::FULL)),
            true,
        ),
        SchemaNode::OneOf { branches, .. } | SchemaNode::AnyOf { branches, .. } => (
            branches
                .iter()
                .map(|branch| project_schema(branch, indices, domains))
                .reduce(union_projection)
                .unwrap_or(Projection::Known(Domain::EMPTY)),
            true,
        ),
        SchemaNode::Any { .. } => (Projection::Known(Domain::FULL), false),
        SchemaNode::Never { .. } => (Projection::Known(Domain::EMPTY), false),
        SchemaNode::Unknown { .. } => (Projection::Unsupported, false),
    };
    match base {
        Projection::Known(domain) if apply_nullable && schema.meta().nullable => {
            Projection::Known(domain.union(Domain::NULL))
        }
        other => other,
    }
}

fn values_projection(values: &[Value]) -> Projection {
    let mut domain = Domain::EMPTY;
    for value in values {
        domain = domain.union(match value {
            Value::Null => Domain::NULL,
            Value::Bool(_) => Domain::BOOLEAN,
            Value::Number(_) => Domain::NUMBER,
            Value::String(_) => Domain::STRING,
            Value::Array(_) => Domain::ARRAY,
            Value::Object(_) => Domain::OBJECT,
        });
    }
    Projection::Known(domain)
}

fn finite_projection(
    enum_values: Option<&[Value]>,
    const_value: Option<&Value>,
) -> Option<Projection> {
    match (enum_values, const_value) {
        (Some(values), Some(value)) => Some(intersect_projection(
            values_projection(values),
            values_projection(std::slice::from_ref(value)),
        )),
        (Some(values), None) => Some(values_projection(values)),
        (None, Some(value)) => Some(values_projection(std::slice::from_ref(value))),
        (None, None) => None,
    }
}

fn union_projection(left: Projection, right: Projection) -> Projection {
    match (left, right) {
        (Projection::Known(left), Projection::Known(right)) => Projection::Known(left.union(right)),
        _ => Projection::Unsupported,
    }
}

fn intersect_projection(left: Projection, right: Projection) -> Projection {
    match (left, right) {
        (Projection::Known(left), Projection::Known(right)) => {
            Projection::Known(left.intersect(right))
        }
        _ => Projection::Unsupported,
    }
}

#[cfg(test)]
mod tests {
    use crate::inputs::InputRecorder;
    use std::fs;

    use serde_json::{Value, json};
    use tempfile::TempDir;

    use super::*;
    use crate::config::{ResolvedConfig, load_single_from_json};
    use crate::diag::{Diagnostic, DiagnosticSink, Severity};
    use crate::ir::{
        AdditionalProperties, ConditionalApplicator, ContainsApplicator, Discriminator, Ir,
        MediaType, NamedSchema, NamedSecurityScheme, OasVersion, Operation, ParamLocation,
        ParamStyle, PatternProperty, PrimitiveType, PropMeta, ResponseStatus, SchemaMeta,
        SchemaNode, SchemaRef, SecKind, SourceRef, TupleRest, ValidationApplicators,
    };
    use crate::loader::load_graph;
    use crate::parse::parse;
    use crate::semantic::{Analyzed, analyze};

    impl MultipartResponsePlan {
        fn into_named(self) -> Option<NamedMultipartResponsePlan> {
            if let Self::Named(plan) = self {
                Some(*plan)
            } else {
                None
            }
        }

        fn as_named(&self) -> Option<&NamedMultipartResponsePlan> {
            if let Self::Named(plan) = self {
                Some(plan)
            } else {
                None
            }
        }

        fn as_positional(&self) -> Option<&PositionalResponsePlan> {
            if let Self::Positional(plan) = self {
                Some(plan)
            } else {
                None
            }
        }
    }

    fn analyzed(document: &Value, client: Value) -> (TempDir, Analyzed, ResolvedConfig) {
        let (temp, analyzed, config, sink) = analyzed_with_diagnostics(document, client);
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        (temp, analyzed, config)
    }

    /// Same as `analyzed`, with the validation block spelled out. Only the tests that turn
    /// validation on need it; everything else keeps the engine off.
    fn analyzed_with_validation(
        document: &Value,
        client: Value,
        validation: Value,
    ) -> (TempDir, Analyzed, ResolvedConfig) {
        let (temp, analyzed, config, sink) =
            analyzed_with_options(document, client, Some(validation));
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        (temp, analyzed, config)
    }

    fn analyzed_with_diagnostics(
        document: &Value,
        client: Value,
    ) -> (TempDir, Analyzed, ResolvedConfig, DiagnosticSink) {
        analyzed_with_options(document, client, None)
    }

    fn analyzed_with_options(
        document: &Value,
        client: Value,
        validation: Option<Value>,
    ) -> (TempDir, Analyzed, ResolvedConfig, DiagnosticSink) {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::write(
            temp.path().join("openapi.json"),
            serde_json::to_vec_pretty(document).expect("document JSON"),
        )
        .expect("document");
        let config = json!({
            "schemaVersion": 1,
            "input": { "path": "openapi.json" },
            "output": "generated",
            "artifacts": {
                "types": true,
                "client": true,
                // The generated engine requires this artifact, and the tests that turn validation
                // on are exactly the ones that name that engine.
                "validators": validation.is_some()
            },
            "client": client,
            "validation": validation
                .unwrap_or_else(|| json!({ "engine": "off", "unchecked": "allow" }))
        });
        let config = load_single_from_json(
            &temp.path().join("oasts.json"),
            &serde_json::to_vec(&config).expect("config JSON"),
        )
        .expect("resolved config");
        let mut sink = DiagnosticSink::new();
        let graph = load_graph(&config, &mut InputRecorder::off(), &mut sink).expect("graph");
        let ir = parse(&graph, &mut sink).expect("IR");
        let analyzed = analyze(ir, &config, &mut sink);
        (temp, analyzed, config, sink)
    }

    /// The single response media plan a one-operation document produces.
    fn response_media_plan(document: &Value) -> ResponseMediaPlan {
        let (_temp, analyzed, config) = analyzed(
            document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        model.operations[0].response_table[0].media[0].clone()
    }

    fn multipart_document(version: &str, schema: Value) -> Value {
        json!({
            "openapi": version,
            "info": { "title": "t", "version": "1" },
            "paths": { "/bundle": { "get": {
                "operationId": "getbundle",
                "responses": { "200": { "description": "ok", "content": { "multipart/form-data": { "schema": schema } } } }
            } } }
        })
    }

    /// The payload kind one declared property is planned with.
    fn part_payload(version: &str, property: Value) -> MultipartResponsePayload {
        let plan = response_media_plan(&multipart_document(
            version,
            json!({ "type": "object", "properties": { "field": property } }),
        ))
        .multipart
        .and_then(MultipartResponsePlan::into_named)
        .expect("multipart plan");
        plan.parts[0].shape.payload
    }

    /// Every property's payload kind (`extra` standing for an undeclared part), planned from one multipart response whose Encoding Object declares a `contentType` for each, and the JSON pointers of the warnings the plan reported.
    fn declared_part_payloads(
        version: &str,
    ) -> (Vec<(String, MultipartResponsePayload)>, Vec<String>) {
        let document = json!({
            "openapi": version,
            "info": { "title": "t", "version": "1" },
            "paths": { "/bundle": { "get": {
                "operationId": "getbundle",
                "responses": { "200": { "description": "ok", "content": { "multipart/form-data": {
                    "schema": {
                        "type": "object",
                        "properties": {
                            "object": { "type": "object" },
                            "integer": { "type": "integer" },
                            "unconstrained": {},
                            "mixed": { "type": "integer" },
                            "unparsable": { "type": "object" },
                            "styled": { "type": "integer" },
                            "tags": { "type": "array", "items": { "type": "string" } },
                            "octet": { "type": "object" },
                            "either": { "type": "object" }
                        },
                        "additionalProperties": { "type": "integer" }
                    },
                    "encoding": {
                        "object": { "contentType": "text/plain" },
                        "integer": { "contentType": "Application/JSON; charset=utf-8" },
                        "unconstrained": { "contentType": "application/json" },
                        "mixed": { "contentType": "application/json, text/plain" },
                        "unparsable": { "contentType": "text/" },
                        "styled": { "contentType": "application/json", "style": "form" },
                        "tags": { "contentType": "text/plain" },
                        "octet": { "contentType": "application/octet-stream" },
                        "either": { "contentType": "text/plain, application/json" },
                        "extra": { "contentType": "application/json" }
                    }
                } } } }
            } } }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        let plan = model.operations[0].response_table[0].media[0]
            .multipart
            .clone()
            .and_then(MultipartResponsePlan::into_named)
            .expect("multipart plan");
        let payloads = plan
            .parts
            .iter()
            .map(|part| (part.name.clone(), part.shape.payload))
            .chain([("extra".to_owned(), plan.additional.payload)])
            .collect();
        let warnings = sink
            .as_slice()
            .iter()
            .filter(|diagnostic| diagnostic.code == CODE_RESPONSE_PART_CONTENT_TYPE_IGNORED)
            .map(|diagnostic| {
                assert_eq!(diagnostic.severity, Severity::Warning);
                diagnostic
                    .json_pointer
                    .as_deref()
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect();
        (payloads, warnings)
    }

    #[test]
    fn a_declared_form_data_boundary_parameter_is_reported_as_ignored() {
        // Only the form-data key is framed by the multipart encoder; a `multipart/mixed` key is sent as the caller's own bytes, whose boundary the declared parameter describes.
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/upload": { "post": {
                    "operationId": "upload",
                    "requestBody": { "content": {
                        "multipart/form-data; Boundary=abc": { "schema": { "type": "object", "properties": { "note": { "type": "string" } } } },
                        "multipart/mixed; boundary=xyz": {}
                    } },
                    "responses": { "204": { "description": "ok" } }
                } },
                "/plain": { "post": {
                    "operationId": "plain",
                    "requestBody": { "content": {
                        "multipart/form-data; charset=utf-8": { "schema": { "type": "object", "properties": { "note": { "type": "string" } } } }
                    } },
                    "responses": { "204": { "description": "ok" } }
                } }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        let _ = build_client_model(&analyzed, &config, &mut sink);
        let reported = sink
            .as_slice()
            .iter()
            .filter(|diagnostic| diagnostic.code == CODE_MULTIPART_BOUNDARY_IGNORED)
            .map(|diagnostic| {
                (
                    diagnostic.severity,
                    diagnostic
                        .json_pointer
                        .as_deref()
                        .unwrap_or_default()
                        .to_owned(),
                    diagnostic.message.clone(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            reported,
            vec![(
                Severity::Warning,
                "/paths/~1upload/post/requestBody/content/multipart~1form-data; Boundary=abc".to_owned(),
                "request body media 'multipart/form-data;boundary=abc' declares a boundary parameter, which is ignored: the multipart encoder sends the boundary its own bytes use".to_owned(),
            )]
        );
    }

    #[test]
    fn a_3_2_response_part_decodes_by_its_declared_content_type() {
        // A text contentType is honoured only where the part's item schema admits a string, so `object`, `unparsable` and `either` keep the JSON decoding their object schema implies, and each part with a refused text value is reported once; `mixed`, an integer listed as JSON and text, decodes by the media it arrives under.
        let pointer = |name: &str| {
            format!(
                "/paths/~1bundle/get/responses/200/content/multipart~1form-data/encoding/{name}"
            )
        };
        assert_eq!(
            declared_part_payloads("3.2.0"),
            (
                vec![
                    ("object".to_owned(), MultipartResponsePayload::Json),
                    ("integer".to_owned(), MultipartResponsePayload::Json),
                    ("unconstrained".to_owned(), MultipartResponsePayload::Wire),
                    ("mixed".to_owned(), MultipartResponsePayload::Selected),
                    ("unparsable".to_owned(), MultipartResponsePayload::Json),
                    ("styled".to_owned(), MultipartResponsePayload::Text),
                    ("tags".to_owned(), MultipartResponsePayload::Text),
                    ("octet".to_owned(), MultipartResponsePayload::Json),
                    ("either".to_owned(), MultipartResponsePayload::Json),
                    ("extra".to_owned(), MultipartResponsePayload::Text),
                ],
                vec![pointer("object"), pointer("unparsable"), pointer("either")],
            )
        );
        assert_eq!(
            declared_part_payloads("3.1.1"),
            (
                vec![
                    ("object".to_owned(), MultipartResponsePayload::Json),
                    ("integer".to_owned(), MultipartResponsePayload::Text),
                    ("unconstrained".to_owned(), MultipartResponsePayload::Wire),
                    ("mixed".to_owned(), MultipartResponsePayload::Text),
                    ("unparsable".to_owned(), MultipartResponsePayload::Json),
                    ("styled".to_owned(), MultipartResponsePayload::Text),
                    ("tags".to_owned(), MultipartResponsePayload::Text),
                    ("octet".to_owned(), MultipartResponsePayload::Json),
                    ("either".to_owned(), MultipartResponsePayload::Json),
                    ("extra".to_owned(), MultipartResponsePayload::Text),
                ],
                Vec::new(),
            )
        );
    }

    /// Per field, the request's default part media and the response's decoded payload.
    type PartMediaByField = (
        Vec<(String, Vec<String>)>,
        Vec<(String, MultipartResponsePayload)>,
    );

    /// For a multipart request and response that both carry `matrix` (an array of integer arrays) and `flat` (an integer array), the request's default part media per field and the response's decoded payload per part.
    fn nested_array_part_media(version: &str) -> PartMediaByField {
        let schema = json!({
            "type": "object",
            "properties": {
                "matrix": { "type": "array", "items": { "type": "array", "items": { "type": "integer" } } },
                "flat": { "type": "array", "items": { "type": "integer" } }
            }
        });
        let document = json!({
            "openapi": version,
            "info": { "title": "t", "version": "1" },
            "paths": { "/grid": { "post": {
                "operationId": "postgrid",
                "requestBody": { "content": { "multipart/form-data": { "schema": schema } } },
                "responses": { "200": { "description": "ok", "content": { "multipart/form-data": { "schema": schema } } } }
            } } }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        let operation = &model.operations[0];
        let request = operation
            .body_plan
            .as_ref()
            .and_then(BodyPlan::multipart_fields)
            .expect("multipart body plan")
            .iter()
            .map(|field| {
                let media = field
                    .serialization
                    .content_media()
                    .expect("content-serialized field");
                (field.name.clone(), media.values.clone())
            })
            .collect();
        let response = operation.response_table[0].media[0]
            .multipart
            .as_ref()
            .and_then(MultipartResponsePlan::as_named)
            .expect("multipart response plan")
            .parts
            .iter()
            .map(|part| (part.name.clone(), part.shape.payload))
            .collect();
        (request, response)
    }

    #[test]
    fn a_3_2_array_inside_a_multipart_part_defaults_to_json() {
        let (request, response) = nested_array_part_media("3.2.0");
        assert_eq!(
            request,
            [
                ("matrix".to_owned(), vec!["application/json".to_owned()]),
                ("flat".to_owned(), vec!["text/plain".to_owned()]),
            ]
        );
        assert_eq!(
            response,
            [
                ("matrix".to_owned(), MultipartResponsePayload::Json),
                ("flat".to_owned(), MultipartResponsePayload::Text),
            ]
        );
        let (request, response) = nested_array_part_media("3.1.1");
        assert_eq!(
            request,
            [
                ("matrix".to_owned(), vec!["text/plain".to_owned()]),
                ("flat".to_owned(), vec!["text/plain".to_owned()]),
            ]
        );
        assert_eq!(
            response,
            [
                ("matrix".to_owned(), MultipartResponsePayload::Text),
                ("flat".to_owned(), MultipartResponsePayload::Text),
            ]
        );
    }

    #[test]
    fn a_3_2_array_of_arrays_has_no_form_style_part_mapping() {
        let codes = |version: &str| {
            let document = json!({
                "openapi": version,
                "info": { "title": "t", "version": "1" },
                "paths": { "/grid": { "post": {
                    "operationId": "postgrid",
                    "requestBody": { "content": { "multipart/form-data": {
                        "schema": { "type": "object", "properties": {
                            "matrix": { "type": "array", "items": { "type": "array", "items": { "type": "integer" } } }
                        } },
                        "encoding": { "matrix": { "style": "form", "explode": true } }
                    } } },
                    "responses": { "204": { "description": "ok" } }
                } } }
            });
            let (_temp, analyzed, config) = analyzed(
                &document,
                json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
            );
            let mut sink = DiagnosticSink::new();
            let model = build_client_model(&analyzed, &config, &mut sink);
            assert_eq!(model.operations.len(), 1);
            sink.as_slice()
                .iter()
                .map(|diagnostic| diagnostic.code)
                .collect::<Vec<_>>()
        };
        assert_eq!(codes("3.2.0"), [CODE_MULTIPART_STYLE_UNDEFINED]);
        assert!(codes("3.1.1").is_empty());
    }

    #[test]
    fn multipart_response_parts_classify_by_shape_not_by_the_wire() {
        // OAS 3.0's binary spelling is the only one that leaves the JSON data model.
        assert_eq!(
            part_payload("3.0.3", json!({ "type": "string", "format": "binary" })),
            MultipartResponsePayload::Binary
        );
        // `format: byte` is base64 *text* on the wire, exactly as the request encoder reads it.
        assert_eq!(
            part_payload("3.0.3", json!({ "type": "string", "format": "byte" })),
            MultipartResponsePayload::Text
        );
        // OAS 3.1 `contentEncoding` says the string arrives already encoded, so it stays text —
        // 3.1 has no binary part spelling this classifier can see.
        assert_eq!(
            part_payload(
                "3.1.0",
                json!({ "type": "string", "contentEncoding": "base64" })
            ),
            MultipartResponsePayload::Text
        );
        assert_eq!(
            part_payload("3.1.0", json!({ "type": "object" })),
            MultipartResponsePayload::Json
        );
        assert_eq!(
            part_payload("3.1.0", json!({ "type": "integer" })),
            MultipartResponsePayload::Text
        );
        // A bare enum without a declared type is a value, never bytes — the arm where this
        // classifier deliberately parts company with `default_part_media`.
        assert_eq!(
            part_payload("3.1.0", json!({ "enum": ["a", "b"] })),
            MultipartResponsePayload::Text
        );
        // An unconstrained property renders as `unknown`, so the part's own Content-Type decides.
        assert_eq!(
            part_payload("3.1.0", json!({})),
            MultipartResponsePayload::Wire
        );
        // An array classifies by its items and repeats; nothing deeper changes the repeat flag.
        let arrays = response_media_plan(&multipart_document(
            "3.0.3",
            json!({
                "type": "object",
                "properties": {
                    "files": { "type": "array", "items": { "type": "string", "format": "binary" } },
                    "labels": { "type": "array", "items": { "type": "string" } }
                }
            }),
        ))
        .multipart
        .and_then(MultipartResponsePlan::into_named)
        .expect("multipart plan");
        assert_eq!(
            arrays.parts[0].shape.payload,
            MultipartResponsePayload::Binary
        );
        assert!(arrays.parts[0].shape.repeated);
        assert_eq!(
            arrays.parts[1].shape.payload,
            MultipartResponsePayload::Text
        );
        assert!(arrays.parts[1].shape.repeated);
    }

    #[test]
    fn multipart_response_parts_follow_refs_and_survive_a_ref_cycle() {
        let document = json!({
            "openapi": "3.0.3",
            "info": { "title": "t", "version": "1" },
            "components": { "schemas": {
                "File": { "type": "string", "format": "binary" },
                "Tree": { "type": "array", "items": { "$ref": "#/components/schemas/Tree" } }
            } },
            "paths": { "/bundle": { "get": {
                "operationId": "getbundle",
                "responses": { "200": { "description": "ok", "content": { "multipart/form-data": { "schema": {
                    "type": "object",
                    "properties": {
                        "file": { "$ref": "#/components/schemas/File" },
                        "tree": { "$ref": "#/components/schemas/Tree" }
                    }
                } } } } }
            } } }
        });
        let plan = response_media_plan(&document)
            .multipart
            .and_then(MultipartResponsePlan::into_named)
            .expect("multipart plan");

        assert_eq!(
            plan.parts[0].shape.payload,
            MultipartResponsePayload::Binary
        );
        assert!(!plan.parts[0].shape.repeated);
        // A ref cycle through `items` bottoms out at the text fallback instead of recursing.
        assert_eq!(plan.parts[1].shape.payload, MultipartResponsePayload::Text);
        assert!(plan.parts[1].shape.repeated);
    }

    #[test]
    fn multipart_response_additional_properties_decide_the_open_fallback() {
        // The published open-ended shape: no declared property, every part admitted.
        let cloudflare = response_media_plan(&multipart_document(
            "3.0.3",
            json!({
                "type": "object",
                "additionalProperties": { "type": "array", "items": { "type": "string", "format": "binary" } }
            }),
        ))
        .multipart
        .and_then(MultipartResponsePlan::into_named)
        .expect("multipart plan");
        assert!(cloudflare.parts.is_empty());
        assert!(cloudflare.open);
        assert_eq!(
            cloudflare.additional.payload,
            MultipartResponsePayload::Binary
        );
        assert!(cloudflare.additional.repeated);

        // A closed schema keeps a decoding rule for an unexpected part; only the type closes.
        let closed = response_media_plan(&multipart_document(
            "3.0.3",
            json!({ "type": "object", "additionalProperties": false }),
        ))
        .multipart
        .and_then(MultipartResponsePlan::into_named)
        .expect("multipart plan");
        assert!(!closed.open);
        assert_eq!(closed.additional.payload, MultipartResponsePayload::Wire);

        // `additionalProperties: true` and an omitted keyword both leave an unconstrained fallback.
        for additional in [json!(true), json!(null)] {
            let mut schema = json!({ "type": "object" });
            if !additional.is_null() {
                schema["additionalProperties"] = additional;
            }
            let plan = response_media_plan(&multipart_document("3.0.3", schema))
                .multipart
                .and_then(MultipartResponsePlan::into_named)
                .expect("multipart plan");
            assert!(plan.open);
            assert_eq!(plan.additional.payload, MultipartResponsePayload::Wire);
        }

        // A response schema that is not object-shaped declares no property to map onto.
        let opaque = response_media_plan(&multipart_document("3.0.3", json!({ "type": "string" })))
            .multipart
            .and_then(MultipartResponsePlan::into_named)
            .expect("multipart plan");
        assert!(opaque.parts.is_empty());
        assert!(opaque.open);
        assert_eq!(opaque.additional.payload, MultipartResponsePayload::Wire);
    }

    #[test]
    fn payload_kind_names_are_the_emitted_descriptor_values() {
        for (payload, name) in [
            (MultipartResponsePayload::Json, "json"),
            (MultipartResponsePayload::Text, "text"),
            (MultipartResponsePayload::Binary, "binary"),
            (MultipartResponsePayload::Wire, "wire"),
        ] {
            assert_eq!(payload.as_str(), name);
        }
    }

    fn client_diagnostics(document: &Value) -> Vec<Diagnostic> {
        client_diagnostics_with(
            document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        )
    }

    fn client_diagnostics_with(document: &Value, client: Value) -> Vec<Diagnostic> {
        let (_temp, analyzed, config) = analyzed(document, client);
        let mut sink = DiagnosticSink::new();
        let _ = build_client_model(&analyzed, &config, &mut sink);
        sink.into_sorted_vec()
    }

    fn form_document(media: &str, schema: Value) -> Value {
        json!({
            "openapi": "3.1.0",
            "paths": { "/forms": { "post": {
                "operationId": "sendForm",
                "requestBody": {
                    "required": true,
                    "content": { media: { "schema": schema } }
                },
                "responses": { "204": { "description": "ok" } }
            }}}
        })
    }

    fn planned_form_fields(media: &str, schema: Value) -> (Vec<FormFieldPlan>, Vec<Diagnostic>) {
        let document = form_document(media, schema);
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);
        let fields = match model.operations[0].body_plan.as_ref().expect("body plan") {
            BodyPlan::FormUrlencoded { fields, .. } | BodyPlan::Multipart { fields, .. } => {
                fields.clone()
            }
            plan => panic!("expected form body plan, got {plan:#?}"),
        };
        (fields, sink.into_sorted_vec())
    }

    #[test]
    fn allof_form_body_merges_properties_in_declaration_order() {
        let (fields, diagnostics) = planned_form_fields(
            "application/x-www-form-urlencoded",
            json!({
                "allOf": [
                    {
                        "type": "object",
                        "required": ["left", "shared"],
                        "properties": {
                            "left": { "type": "string" },
                            "shared": { "type": "string" }
                        }
                    },
                    {
                        "type": "object",
                        "required": ["right"],
                        "properties": {
                            "shared": { "type": "string" },
                            "right": { "type": "boolean" }
                        }
                    }
                ]
            }),
        );

        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert_eq!(
            fields
                .iter()
                .map(|field| (field.name.as_str(), field.required))
                .collect::<Vec<_>>(),
            [("left", true), ("shared", true), ("right", true)]
        );
    }

    #[test]
    fn oneof_form_body_unions_properties_and_requires_only_common_required_names() {
        let (fields, diagnostics) = planned_form_fields(
            "application/x-www-form-urlencoded",
            json!({
                "oneOf": [
                    {
                        "type": "object",
                        "required": ["name"],
                        "properties": {
                            "name": { "type": "string" },
                            "forum": { "type": "boolean" }
                        }
                    },
                    {
                        "type": "object",
                        "required": ["name"],
                        "properties": {
                            "name": { "type": "string" },
                            "text": { "type": "integer" }
                        }
                    }
                ]
            }),
        );

        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert_eq!(
            fields
                .iter()
                .map(|field| (field.name.as_str(), field.required))
                .collect::<Vec<_>>(),
            [("name", true), ("forum", false), ("text", false)]
        );
    }

    /// The rule that decides whether valid callers work at runtime. An instance of a `oneOf` may
    /// match one branch only, so a name the other branch requires is a name this instance will not
    /// carry — and `serializeUrlencoded` throws on a missing required field. Required has to mean
    /// "required whichever branch you sent", which is required in every branch.
    #[test]
    fn a_name_required_by_one_alternative_is_optional_on_the_merged_list() {
        let (fields, diagnostics) = planned_form_fields(
            "application/x-www-form-urlencoded",
            json!({
                "oneOf": [
                    {
                        "type": "object",
                        "required": ["shared", "only_left"],
                        "properties": {
                            "shared": { "type": "string" },
                            "only_left": { "type": "string" }
                        }
                    },
                    {
                        "type": "object",
                        "required": ["shared"],
                        "properties": {
                            "shared": { "type": "string" },
                            "only_left": { "type": "string" }
                        }
                    }
                ]
            }),
        );

        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert_eq!(
            fields
                .iter()
                .map(|field| (field.name.as_str(), field.required))
                .collect::<Vec<_>>(),
            [("shared", true), ("only_left", false)]
        );
    }

    #[test]
    fn anyof_multipart_body_unions_properties() {
        let (fields, diagnostics) = planned_form_fields(
            "multipart/form-data",
            json!({
                "anyOf": [
                    {
                        "type": "object",
                        "required": ["shared", "first"],
                        "properties": {
                            "shared": { "type": "string" },
                            "first": { "type": "string" }
                        }
                    },
                    {
                        "type": "object",
                        "required": ["shared", "second"],
                        "properties": {
                            "shared": { "type": "string" },
                            "second": { "type": "boolean" }
                        }
                    }
                ]
            }),
        );

        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert_eq!(
            fields
                .iter()
                .map(|field| (field.name.as_str(), field.required))
                .collect::<Vec<_>>(),
            [("shared", true), ("first", false), ("second", false)]
        );
    }

    #[test]
    fn nested_allof_inside_oneof_merges_recursively() {
        let (fields, diagnostics) = planned_form_fields(
            "application/x-www-form-urlencoded",
            json!({
                "oneOf": [
                    {
                        "allOf": [
                            {
                                "type": "object",
                                "required": ["common"],
                                "properties": { "common": { "type": "string" } }
                            },
                            {
                                "type": "object",
                                "properties": { "left": { "type": "boolean" } }
                            }
                        ]
                    },
                    {
                        "type": "object",
                        "required": ["common"],
                        "properties": {
                            "common": { "type": "string" },
                            "right": { "type": "integer" }
                        }
                    }
                ]
            }),
        );

        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert_eq!(
            fields
                .iter()
                .map(|field| (field.name.as_str(), field.required))
                .collect::<Vec<_>>(),
            [("common", true), ("left", false), ("right", false)]
        );
    }

    #[test]
    fn alternative_property_required_in_only_one_branch_is_optional() {
        let (fields, diagnostics) = planned_form_fields(
            "application/x-www-form-urlencoded",
            json!({
                "oneOf": [
                    {
                        "type": "object",
                        "required": ["shared"],
                        "properties": { "shared": { "type": "string" } }
                    },
                    {
                        "type": "object",
                        "properties": { "shared": { "type": "string" } }
                    }
                ]
            }),
        );

        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert_eq!(fields.len(), 1);
        assert!(!fields[0].required);
    }

    #[test]
    fn scalar_form_body_reports_oasts1421_at_the_media_entry() {
        let document = form_document(
            "application/x-www-form-urlencoded",
            json!({ "type": "string" }),
        );
        let diagnostics = client_diagnostics(&document);
        let diagnostic = diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == CODE_FORM_SCHEMA_PROPERTIES)
            .expect("OASTS5106 diagnostic");

        assert_eq!(diagnostic.severity, Severity::Error);
        assert!(
            diagnostic
                .message
                .contains("application/x-www-form-urlencoded")
        );
        assert_eq!(
            diagnostic.json_pointer.as_deref(),
            Some("/paths/~1forms/post/requestBody/content/application~1x-www-form-urlencoded")
        );
    }

    #[test]
    fn anyof_form_property_with_different_enums_merges_as_anyof() {
        let document = form_document(
            "application/x-www-form-urlencoded",
            json!({
                "anyOf": [
                    {
                        "type": "object",
                        "properties": { "value": { "type": "integer", "enum": [4] } }
                    },
                    {
                        "type": "object",
                        "properties": { "value": { "type": "integer", "enum": [5] } }
                    }
                ]
            }),
        );
        let (_temp, analyzed, _config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let media = &analyzed.ir.operations[0]
            .request_body
            .as_ref()
            .expect("request body")
            .media_types[0];
        let projector = PrimitiveDomainProjector::new(&analyzed.ir);
        let properties = collect_form_properties(&media.schema, &projector)
            .expect("composed form properties")
            .into_iter()
            .collect::<Vec<_>>();

        assert_eq!(properties.len(), 1);
        let schema = properties[0].schema.as_ref();
        assert!(matches!(
            schema,
            SchemaNode::AnyOf {
                branches,
                discriminator,
                meta,
            } if branches.len() == 2
                && discriminator.is_none()
                && meta == &SchemaMeta::default()
                && matches!(
                branches.as_slice(),
                [
                    SchemaNode::Primitive {
                        enum_values: Some(first),
                        ..
                    },
                    SchemaNode::Primitive {
                        enum_values: Some(second),
                        ..
                    }
                ] if first == &[json!(4)] && second == &[json!(5)]
            )
        ));
    }

    #[test]
    fn allof_form_property_with_different_constraints_merges_as_allof() {
        let document = form_document(
            "application/x-www-form-urlencoded",
            json!({
                "allOf": [
                    {
                        "type": "object",
                        "properties": { "value": { "type": "integer", "minimum": 1 } }
                    },
                    {
                        "type": "object",
                        "properties": { "value": { "type": "integer", "minimum": 2 } }
                    }
                ]
            }),
        );
        let (_temp, analyzed, _config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let media = &analyzed.ir.operations[0]
            .request_body
            .as_ref()
            .expect("request body")
            .media_types[0];
        let projector = PrimitiveDomainProjector::new(&analyzed.ir);
        let mut properties = collect_form_properties(&media.schema, &projector)
            .expect("composed form properties")
            .into_iter()
            .collect::<Vec<_>>();

        assert_eq!(properties.len(), 1);
        let schema = properties[0].schema.as_ref();
        assert!(matches!(
            schema,
            SchemaNode::AllOf { branches, meta }
                if branches.len() == 2 && meta == &SchemaMeta::default()
        ));

        merge_form_property_schema(
            &mut properties[0].schema,
            Cow::Owned(SchemaNode::Primitive {
                ty: PrimitiveType::Boolean,
                format: None,
                enum_values: None,
                const_value: None,
                meta: SchemaMeta::default(),
            }),
            FormPropertyMerge::AllOf,
        );
        assert!(matches!(
            properties[0].schema.as_ref(),
            SchemaNode::AllOf { branches, .. } if branches.len() == 3
        ));
    }

    #[test]
    fn three_disagreeing_form_property_alternatives_make_one_flat_anyof() {
        let document = form_document(
            "application/x-www-form-urlencoded",
            json!({
                "anyOf": [
                    {
                        "type": "object",
                        "properties": { "value": { "type": "integer", "enum": [1] } }
                    },
                    {
                        "type": "object",
                        "properties": { "value": { "type": "integer", "enum": [2] } }
                    },
                    {
                        "type": "object",
                        "properties": { "value": { "type": "integer", "enum": [3] } }
                    }
                ]
            }),
        );
        let (_temp, analyzed, _config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let media = &analyzed.ir.operations[0]
            .request_body
            .as_ref()
            .expect("request body")
            .media_types[0];
        let projector = PrimitiveDomainProjector::new(&analyzed.ir);
        let properties = collect_form_properties(&media.schema, &projector)
            .expect("composed form properties")
            .into_iter()
            .collect::<Vec<_>>();

        assert_eq!(properties.len(), 1);
        assert!(matches!(
            properties[0].schema.as_ref(),
            SchemaNode::AnyOf { branches, .. } if branches.len() == 3
        ));
    }

    #[test]
    fn structurally_equal_form_property_duplicates_stay_borrowed_and_unwrapped() {
        let document = form_document(
            "application/x-www-form-urlencoded",
            json!({
                "anyOf": [
                    {
                        "type": "object",
                        "properties": { "value": { "type": "integer", "enum": [4] } }
                    },
                    {
                        "type": "object",
                        "properties": { "value": { "type": "integer", "enum": [4] } }
                    }
                ]
            }),
        );
        let (_temp, analyzed, _config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let media = &analyzed.ir.operations[0]
            .request_body
            .as_ref()
            .expect("request body")
            .media_types[0];
        let projector = PrimitiveDomainProjector::new(&analyzed.ir);
        let properties = collect_form_properties(&media.schema, &projector)
            .expect("composed form properties")
            .into_iter()
            .collect::<Vec<_>>();

        assert_eq!(properties.len(), 1);
        assert!(matches!(properties[0].schema, Cow::Borrowed(_)));
        assert!(matches!(
            properties[0].schema.as_ref(),
            SchemaNode::Primitive { .. }
        ));
    }

    #[test]
    fn structural_form_property_equality_ignores_every_nested_source() {
        let string_schema = |pointer: &str| SchemaNode::Primitive {
            ty: PrimitiveType::String,
            format: None,
            enum_values: None,
            const_value: None,
            meta: SchemaMeta {
                source: SourceRef::new("schema.yaml", pointer),
                ..SchemaMeta::default()
            },
        };
        let applicators = ValidationApplicators {
            not: Some(Box::new(string_schema("/not"))),
            property_names: Some(Box::new(string_schema("/propertyNames"))),
            pattern_properties: vec![PatternProperty {
                pattern: "^x".to_owned(),
                schema: string_schema("/patternProperties"),
                type_key: None,
            }],
            contains: Some(Box::new(ContainsApplicator {
                schema: Box::new(string_schema("/contains")),
                min_contains: Some(1),
                max_contains: Some(2),
            })),
            dependent_schemas: vec![("flag".to_owned(), string_schema("/dependentSchemas/flag"))],
            conditional: Some(Box::new(ConditionalApplicator {
                condition: Box::new(string_schema("/if")),
                then_schema: Some(Box::new(string_schema("/then"))),
                else_schema: Some(Box::new(string_schema("/else"))),
            })),
            unevaluated_properties: Some(Box::new(string_schema("/unevaluatedProperties"))),
            unevaluated_items: Some(Box::new(string_schema("/unevaluatedItems"))),
        };
        let mut left = SchemaNode::AllOf {
            branches: vec![
                SchemaNode::Ref {
                    target: SchemaRef {
                        source_id: "schema.yaml".to_owned(),
                        json_pointer: "/component".to_owned(),
                    },
                    meta: SchemaMeta {
                        source: SourceRef::new("schema.yaml", "/ref"),
                        ..SchemaMeta::default()
                    },
                },
                string_schema("/primitive"),
                SchemaNode::Finite {
                    enum_values: Some(vec![json!("value")]),
                    const_value: None,
                    meta: SchemaMeta {
                        source: SourceRef::new("schema.yaml", "/finite"),
                        ..SchemaMeta::default()
                    },
                },
                SchemaNode::Object {
                    properties: vec![(
                        "field".to_owned(),
                        string_schema("/object/properties/field"),
                        PropMeta {
                            required: true,
                            read_only: false,
                            write_only: false,
                        },
                    )],
                    additional_properties: AdditionalProperties::Schema(Box::new(string_schema(
                        "/object/additionalProperties",
                    ))),
                    dependent_required: Vec::new(),
                    finite: None,
                    extra_required: Vec::new(),
                    meta: SchemaMeta {
                        source: SourceRef::new("schema.yaml", "/object"),
                        ..SchemaMeta::default()
                    },
                },
                SchemaNode::Object {
                    properties: Vec::new(),
                    additional_properties: AdditionalProperties::Allowed(Some(Box::new(
                        string_schema("/openObject/additionalProperties"),
                    ))),
                    dependent_required: Vec::new(),
                    finite: None,
                    extra_required: Vec::new(),
                    meta: SchemaMeta {
                        source: SourceRef::new("schema.yaml", "/openObject"),
                        ..SchemaMeta::default()
                    },
                },
                SchemaNode::Array {
                    items: Box::new(string_schema("/array/items")),
                    finite: None,
                    meta: SchemaMeta {
                        source: SourceRef::new("schema.yaml", "/array"),
                        ..SchemaMeta::default()
                    },
                },
                SchemaNode::Tuple {
                    prefix_items: vec![string_schema("/tuple/prefixItems/0")],
                    rest: TupleRest::Schema(Box::new(string_schema("/tuple/items"))),
                    finite: None,
                    meta: SchemaMeta {
                        source: SourceRef::new("schema.yaml", "/tuple"),
                        ..SchemaMeta::default()
                    },
                },
                SchemaNode::AllOf {
                    branches: vec![string_schema("/allOf/0")],
                    meta: SchemaMeta {
                        source: SourceRef::new("schema.yaml", "/allOf"),
                        ..SchemaMeta::default()
                    },
                },
                SchemaNode::OneOf {
                    branches: vec![string_schema("/oneOf/0")],
                    discriminator: Some(Box::new(Discriminator {
                        property_name: "kind".to_owned(),
                        mapping: Vec::new(),
                        default_mapping: None,
                        parent_requires: false,
                        source: SourceRef::new("schema.yaml", "/oneOf/discriminator"),
                    })),
                    meta: SchemaMeta {
                        source: SourceRef::new("schema.yaml", "/oneOf"),
                        ..SchemaMeta::default()
                    },
                },
                SchemaNode::AnyOf {
                    branches: vec![string_schema("/anyOf/0")],
                    discriminator: Some(Box::new(Discriminator {
                        property_name: "kind".to_owned(),
                        mapping: Vec::new(),
                        default_mapping: None,
                        parent_requires: false,
                        source: SourceRef::new("schema.yaml", "/anyOf/discriminator"),
                    })),
                    meta: SchemaMeta {
                        source: SourceRef::new("schema.yaml", "/anyOf"),
                        ..SchemaMeta::default()
                    },
                },
                SchemaNode::Any {
                    meta: SchemaMeta {
                        validation_applicators: Some(Box::default()),
                        source: SourceRef::new("schema.yaml", "/any"),
                        ..SchemaMeta::default()
                    },
                },
                SchemaNode::Never {
                    meta: SchemaMeta {
                        source: SourceRef::new("schema.yaml", "/never"),
                        ..SchemaMeta::default()
                    },
                },
                SchemaNode::Unknown {
                    reason: "test".to_owned(),
                    meta: SchemaMeta {
                        source: SourceRef::new("schema.yaml", "/unknown"),
                        ..SchemaMeta::default()
                    },
                },
            ],
            meta: SchemaMeta {
                validation_applicators: Some(Box::new(applicators)),
                source: SourceRef::new("schema.yaml", "/root"),
                ..SchemaMeta::default()
            },
        };
        let mut right = left.clone();
        clear_schema_provenance(&mut right);

        assert!(schemas_structurally_equal(&left, &right));
        clear_schema_provenance(&mut left);
        assert_eq!(left, right);
    }

    #[test]
    fn structural_form_property_equality_holds_where_optional_children_are_absent() {
        let sourced = |source: &str, pointer: &str| SchemaMeta {
            source: SourceRef::new(source, pointer),
            ..SchemaMeta::default()
        };
        let string_schema = |source: &str, pointer: &str| SchemaNode::Primitive {
            ty: PrimitiveType::String,
            format: None,
            enum_values: None,
            const_value: None,
            meta: sourced(source, pointer),
        };
        let conditional = |source: &str, then_schema, else_schema| SchemaNode::Any {
            meta: SchemaMeta {
                validation_applicators: Some(Box::new(ValidationApplicators {
                    conditional: Some(Box::new(ConditionalApplicator {
                        condition: Box::new(string_schema(source, "/if")),
                        then_schema,
                        else_schema,
                    })),
                    ..ValidationApplicators::default()
                })),
                ..sourced(source, "/conditional")
            },
        };
        let build = |source: &str, additional_properties: AdditionalProperties| SchemaNode::AllOf {
            branches: vec![
                SchemaNode::Object {
                    properties: vec![(
                        "field".to_owned(),
                        string_schema(source, "/object/properties/field"),
                        PropMeta {
                            required: true,
                            read_only: false,
                            write_only: false,
                        },
                    )],
                    additional_properties,
                    dependent_required: Vec::new(),
                    finite: None,
                    extra_required: Vec::new(),
                    meta: sourced(source, "/object"),
                },
                SchemaNode::Tuple {
                    prefix_items: vec![string_schema(source, "/tuple/prefixItems/0")],
                    rest: TupleRest::Forbidden,
                    finite: None,
                    meta: sourced(source, "/tuple"),
                },
                conditional(source, Some(Box::new(string_schema(source, "/then"))), None),
                conditional(source, None, Some(Box::new(string_schema(source, "/else")))),
            ],
            meta: sourced(source, "/root"),
        };
        let left = build("left.yaml", AdditionalProperties::Forbidden);
        let right = build("right.yaml", AdditionalProperties::Forbidden);

        assert_ne!(left, right, "the two sides differ in provenance");
        assert!(schemas_structurally_equal(&left, &right));
        assert!(!schemas_structurally_equal(
            &left,
            &build("right.yaml", AdditionalProperties::Allowed(None))
        ));
    }

    #[test]
    fn form_property_ref_collection_cycle_and_missing_edges_are_total() {
        let missing = SchemaNode::Ref {
            target: SchemaRef {
                source_id: "missing.yaml".to_owned(),
                json_pointer: "/schema".to_owned(),
            },
            meta: SchemaMeta::default(),
        };
        let empty_ir = Ir::default();
        let empty_projector = PrimitiveDomainProjector::new(&empty_ir);
        assert!(
            collect_form_properties_inner(&missing, &empty_projector, &mut HashSet::new())
                .expect("missing refs are total")
                .into_iter()
                .next()
                .is_none()
        );

        let mut invalid_indices = HashMap::new();
        invalid_indices.insert(("missing.yaml", "/schema"), 0);
        let invalid_projector = PrimitiveDomainProjector {
            schemas: &[],
            indices: invalid_indices,
            domains: Vec::new(),
        };
        assert!(
            collect_form_properties_inner(&missing, &invalid_projector, &mut HashSet::new())
                .expect("an absent indexed schema is total")
                .into_iter()
                .next()
                .is_none()
        );

        let source = SourceRef::new("cycle.yaml", "/components/schemas/Cycle");
        let cycle_ir = Ir {
            schemas: vec![NamedSchema {
                name: "Cycle".to_owned(),
                schema: SchemaNode::Ref {
                    target: SchemaRef {
                        source_id: source.source_id.clone(),
                        json_pointer: source.json_pointer.clone(),
                    },
                    meta: SchemaMeta::default(),
                },
                source,
            }],
            ..Ir::default()
        };
        let cycle_projector = PrimitiveDomainProjector::new(&cycle_ir);
        let mut visiting = HashSet::new();
        visiting.insert(0);
        assert!(
            collect_form_properties_inner(
                &cycle_ir.schemas[0].schema,
                &cycle_projector,
                &mut visiting,
            )
            .expect("cycles are total")
            .into_iter()
            .next()
            .is_none()
        );

        let unknown = SchemaNode::Unknown {
            reason: "test".to_owned(),
            meta: SchemaMeta::default(),
        };
        assert!(
            collect_form_properties_inner(&unknown, &empty_projector, &mut HashSet::new())
                .expect("unknown schemas are total")
                .into_iter()
                .next()
                .is_none()
        );
    }

    #[test]
    #[should_panic(expected = "expected form body plan")]
    fn planned_form_fields_rejects_a_non_form_plan() {
        let _ = planned_form_fields("application/json", json!({ "type": "object" }));
    }

    fn classifier_media(name: &str, streaming_marked: bool) -> MediaType {
        MediaType {
            essence: name.to_owned(),
            full: name.to_owned(),
            // Every classifier fixture is a concrete media; range_kind is inert for decoder tests.
            range_kind: MediaRangeKind::Concrete,
            raw_name: name.to_owned(),
            schema: SchemaNode::Any {
                meta: SchemaMeta::default(),
            },
            schema_present: false,
            examples: Vec::new(),
            encodings: Vec::new(),
            prefix_encodings: Vec::new(),
            item_encoding: None,
            streaming_marked,
            sequence: None,
            oas_version: OasVersion::V3_1,
            source: SourceRef::new("openapi.json", "/media"),
        }
    }

    fn test_meta(pointer: &str) -> SchemaMeta {
        SchemaMeta {
            source: SourceRef::new("openapi.json", pointer),
            ..SchemaMeta::default()
        }
    }

    fn test_primitive(ty: PrimitiveType, pointer: &str) -> SchemaNode {
        SchemaNode::Primitive {
            ty,
            format: None,
            enum_values: None,
            const_value: None,
            meta: test_meta(pointer),
        }
    }

    fn projection_chain(length: usize, missing_terminal: bool) -> Ir {
        assert!(length > 0);
        let mut schemas = Vec::with_capacity(length);
        for index in 0..length {
            let name = format!("S{index}");
            let pointer = format!("/components/schemas/{name}");
            let schema = if index + 1 < length {
                SchemaNode::Ref {
                    target: SchemaRef {
                        source_id: "openapi.json".to_owned(),
                        json_pointer: format!("/components/schemas/S{}", index + 1),
                    },
                    meta: test_meta(&pointer),
                }
            } else if missing_terminal {
                SchemaNode::Ref {
                    target: SchemaRef {
                        source_id: "openapi.json".to_owned(),
                        json_pointer: "/components/schemas/Missing".to_owned(),
                    },
                    meta: test_meta(&pointer),
                }
            } else {
                test_primitive(PrimitiveType::String, &pointer)
            };
            schemas.push(NamedSchema {
                name,
                schema,
                source: SourceRef::new("openapi.json", pointer),
            });
        }
        Ir {
            schemas,
            ..Ir::default()
        }
    }

    #[test]
    fn accept_builder_orders_concrete_then_typed_ranges_then_any() {
        use MediaRangeKind::{Any, Concrete, TypeRange};
        for (declared, expected) in [
            (
                vec![
                    ("application/xml", Concrete),
                    ("application/json", Concrete),
                    ("text/plain", Concrete),
                ],
                Some("application/json, application/xml, text/plain"),
            ),
            (
                vec![
                    ("*/*", Any),
                    ("text/*", TypeRange),
                    ("application/json", Concrete),
                    ("image/*", TypeRange),
                ],
                Some("application/json, image/*, text/*, */*"),
            ),
            (
                vec![
                    ("application/json", Concrete),
                    ("application/json", Concrete),
                    ("text/plain", Concrete),
                    ("*/*", Any),
                    ("*/*", Any),
                ],
                Some("application/json, text/plain, */*"),
            ),
            // A parameterized type range is bucketed by its parsed kind, never by a full-string
            // probe: its canonical carries `*` mid-string, yet it stays out of the concrete set.
            (
                vec![("text/*;q=0.5", TypeRange), ("application/json", Concrete)],
                Some("application/json, text/*;q=0.5"),
            ),
            (Vec::new(), None),
        ] {
            assert_eq!(
                build_accept(declared.into_iter()),
                expected.map(str::to_owned)
            );
        }
    }

    #[test]
    fn builds_operation_plans_in_ir_order_with_resolved_defaults_and_tables() {
        let document = json!({
            "openapi": "3.1.0",
            "servers": [{
                "url": "https://{host}/v1",
                "variables": { "host": { "default": "api.example.test" } }
            }],
            "security": [{}],
            "paths": {
                "/first/{id}": {
                    "post": {
                        "operationId": "first",
                        "parameters": [
                            {
                                "name": "id", "in": "path", "required": true,
                                "style": "label", "explode": true,
                                "schema": { "type": "string" }
                            },
                            {
                                "name": "search", "in": "query",
                                "schema": { "type": "array", "items": { "type": "string" } }
                            },
                            {
                                "name": "X-Trace", "in": "header",
                                "schema": { "type": "string" }
                            }
                        ],
                        "requestBody": {
                            "content": {
                                "text/plain": { "schema": { "type": "string" } },
                                "application/json": { "schema": { "type": "object" } }
                            }
                        },
                        "responses": {
                            "default": {
                                "description": "fallback",
                                "content": { "*/*": { "schema": { "type": "string" } } }
                            },
                            "404": {
                                "description": "missing",
                                "content": { "text/plain": { "schema": { "type": "string" } } }
                            },
                            "200": {
                                "description": "ok",
                                "content": { "application/json": { "schema": { "type": "object" } } }
                            },
                            "2XX": { "description": "range" }
                        }
                    }
                },
                "/second": {
                    "get": { "operationId": "second", "responses": { "204": { "description": "empty" } } }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({
                "authEnforcement": "types",
                "baseUrl": { "source": "server", "index": 0 }
            }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);

        assert_eq!(model.operations.len(), 2);
        let first = &model.operations[0];
        assert_eq!(first.operation_index, 0);
        assert_eq!(first.param_plans.len(), 3);
        assert_eq!(
            first.param_plans[0].resolved,
            ResolvedParameterSerialization {
                location: ParamLocation::Path,
                style: ParamStyle::Label,
                explode: true,
                allow_reserved: false,
                helper: HelperId::PathLabelExplode,
            }
        );
        assert_eq!(
            first.param_plans[1].resolved.helper,
            HelperId::QueryFormExplode
        );
        assert_eq!(first.param_plans[2].resolved.helper, HelperId::HeaderSimple);
        let body = first.body_plan.as_ref().expect("body plan");
        let (arms, all_concrete) = body.discriminated_arms().expect("discriminated body");
        assert!(body.multipart_fields().is_none());
        // Discriminated arms are ordered by canonical-full-type byte order, not source order (the
        // request body declares `text/plain` before `application/json`).
        assert_eq!(
            arms.iter()
                .map(|arm| arm.media.as_str())
                .collect::<Vec<_>>(),
            ["application/json", "text/plain"]
        );
        assert!(all_concrete);
        assert_eq!(
            first
                .response_table
                .iter()
                .map(|entry| (&entry.match_key, entry.kind))
                .collect::<Vec<_>>(),
            [
                (&"200".to_owned(), ResponseMatchKind::Exact),
                (&"404".to_owned(), ResponseMatchKind::Exact),
                (&"2XX".to_owned(), ResponseMatchKind::Range),
                (&"default".to_owned(), ResponseMatchKind::Default),
            ]
        );
        assert_eq!(
            first.accept.as_deref(),
            Some("application/json, text/plain, */*")
        );
        assert!(matches!(
            first.response_table[2].payload,
            PayloadDisposition::NoPayload
        ));
        assert!(first.response_table[3].content_type_discriminated);
        assert!(matches!(
            &first.base_url,
            BaseUrlPlan::Server { index: 0, servers } if servers[0].url == "https://{host}/v1"
        ));
        assert_eq!(first.auth_plan, vec![Vec::new()]);
        assert_eq!(first.credential_headers, ["authorization"]);
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
    }

    #[test]
    fn response_media_plans_key_on_canonical_full_type() {
        // A parameter-differing key is a distinct response arm keyed on its canonical full type,
        // while decoding stays essence-keyed: `application/json;stream=watch` decodes as JSON.
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/watch": {
                    "get": {
                        "operationId": "watch",
                        "responses": {
                            "200": {
                                "description": "ok",
                                "content": {
                                    "application/json": { "schema": { "type": "object" } },
                                    "application/json; stream=watch": { "schema": { "type": "object" } }
                                }
                            }
                        }
                    }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);
        let response = &model.operations[0].response_table[0];
        assert!(response.content_type_discriminated);
        assert_eq!(
            response
                .media
                .iter()
                .map(|media| media.media.as_str())
                .collect::<Vec<_>>(),
            ["application/json", "application/json;stream=watch"]
        );
        assert!(
            response
                .media
                .iter()
                .all(|media| media.decoder == DecoderClass::Json)
        );
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
    }

    /// `emit::response_media_names` aliases colliding media tags positionally, and validators and
    /// zod feed it `ResponseEntry::media_types` while the client feeds it `ResponsePlan::media`.
    /// The two must stay in the same order or a collision would name the declaration after one
    /// schema and the call after another. Request arms are sorted by media type; responses must
    /// not be.
    #[test]
    fn response_media_plans_preserve_the_declared_media_order() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/report": {
                    "get": {
                        "operationId": "report",
                        "responses": {
                            "200": {
                                "description": "ok",
                                "content": {
                                    "application/vnd.zeta+json": { "schema": { "type": "object" } },
                                    "application/vnd.alpha+json": { "schema": { "type": "string" } }
                                }
                            }
                        }
                    }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);
        let declared = analyzed.ir.operations[0].responses[0]
            .media_types
            .iter()
            .map(|media| media.full.as_str())
            .collect::<Vec<_>>();
        let planned = model.operations[0].response_table[0]
            .media
            .iter()
            .map(|media| media.media.as_str())
            .collect::<Vec<_>>();
        assert_eq!(declared, planned);
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
    }

    #[test]
    fn schemaless_response_media_plan_carries_the_ir_node() {
        // A `content` entry with no `schema` keyword still carries the IR's unconstrained node, so
        // the client renders the same payload type the types artifact renders for that entry. An
        // `Option` here would erase the node and let the two artifacts disagree.
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/report": {
                    "get": {
                        "operationId": "report",
                        "responses": {
                            "200": {
                                "description": "ok",
                                "content": { "text/csv": {} }
                            }
                        }
                    }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);
        let response = &model.operations[0].response_table[0];
        let ir_media = &analyzed.ir.operations[0].responses[0].media_types[0];
        assert!(!ir_media.schema_present);
        assert_eq!(response.media[0].schema, ir_media.schema);
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
    }

    #[test]
    fn request_body_arms_discriminate_on_canonical_full_media_types() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/submit": {
                    "post": {
                        "operationId": "submit",
                        "requestBody": {
                            "content": {
                                "application/json; v=2": { "schema": { "type": "object" } },
                                "application/json; v=1": { "schema": { "type": "object" } }
                            }
                        },
                        "responses": {
                            "200": {
                                "description": "ok",
                                "content": {
                                    "application/json; profile=full": { "schema": { "type": "object" } },
                                    "application/json": { "schema": { "type": "object" } }
                                }
                            }
                        }
                    }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);
        let operation = &model.operations[0];
        let (arms, all_concrete) = operation
            .body_plan
            .as_ref()
            .expect("body plan")
            .discriminated_arms()
            .expect("discriminated body");
        // Two parameter-differing JSON keys are two distinct arms, ordered by canonical byte order
        // regardless of source order.
        assert_eq!(
            arms.iter()
                .map(|arm| arm.media.as_str())
                .collect::<Vec<_>>(),
            ["application/json;v=1", "application/json;v=2"]
        );
        assert!(all_concrete);
        // Essence-based classification: a parameterized JSON key still serializes as JSON.
        assert!(
            arms.iter()
                .all(|arm| matches!(arm.plan, BodyPlan::Json { .. }))
        );
        // Accept lists canonical full response forms in deterministic order.
        assert_eq!(
            operation.accept.as_deref(),
            Some("application/json, application/json;profile=full")
        );
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
    }

    #[test]
    fn builds_multipart_field_plans_from_property_order_and_version_defaults() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/upload": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "multipart/form-data": {
                                    "schema": {
                                        "type": "object",
                                        "required": ["meta"],
                                        "properties": {
                                            "meta": { "type": "object" },
                                            "file": { "type": "string", "contentEncoding": "binary" }
                                        }
                                    },
                                    "encoding": {
                                        "meta": { "contentType": "application/json, application/*" },
                                        "file": { "style": "form", "explode": false }
                                    }
                                }
                            }
                        },
                        "responses": { "204": { "description": "empty" } }
                    }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);
        let body = model.operations[0].body_plan.as_ref().expect("body plan");
        let fields = body.multipart_fields().expect("multipart body");
        assert!(body.discriminated_arms().is_none());
        assert!(urlencoded_fields(body).is_none());

        assert_eq!(
            fields
                .iter()
                .map(|field| field.name.as_str())
                .collect::<Vec<_>>(),
            ["meta", "file"]
        );
        assert!(fields[0].required);
        assert!(fields[0].wrapper.wrapped);
        assert!(!fields[0].wrapper.content_type_literal);
        assert!(matches!(
            fields[0].serialization,
            FieldSerializationPlan::Content { .. }
        ));
        // `application/json, application/*`: the object schema classifies the wildcard tier via the
        // object fallback, so both admitted media types resolve to JSON payloads.
        assert_eq!(
            fields[0]
                .serialization
                .content_media()
                .expect("content branch")
                .payloads,
            [PayloadKind::Json, PayloadKind::Json]
        );
        assert!(matches!(
            fields[1].serialization,
            FieldSerializationPlan::Style {
                style: ParamStyle::Form,
                explode: false,
                ..
            }
        ));
        assert!(fields[1].serialization.content_media().is_none());
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
    }

    #[test]
    fn multipart_content_encoding_preserves_only_string_shaped_payloads() {
        // A `contentEncoding` annotation means a string instance is already encoded. An object part
        // keeps its JSON payload, while a string part passes its UTF-8 bytes through as text.
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/upload": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "multipart/form-data": {
                                    "schema": {
                                        "type": "object",
                                        "properties": {
                                            "structured": { "type": "object", "contentEncoding": "binary" },
                                            "raw": { "type": "string", "contentEncoding": "binary" }
                                        }
                                    }
                                }
                            }
                        },
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);
        let fields = model.operations[0]
            .body_plan
            .as_ref()
            .expect("body plan")
            .multipart_fields()
            .expect("multipart body");
        let field = |name: &str| {
            fields
                .iter()
                .find(|field| field.name == name)
                .expect("field")
        };
        // Object part: JSON payload and object input preserved.
        let structured = field("structured");
        assert!(matches!(structured.schema, SchemaNode::Object { .. }));
        assert_eq!(
            structured
                .serialization
                .content_media()
                .expect("content")
                .values,
            ["application/json"]
        );
        assert_eq!(field_payloads(structured), [PayloadKind::Json]);
        // The encoded instance string remains a text payload; no CTE header is planned.
        assert_eq!(field_payloads(field("raw")), [PayloadKind::Text]);
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
    }

    #[test]
    fn multipart_content_encoding_classifies_through_conjunction_branches() {
        // A 3.1 part schema carrying `contentEncoding` beside a `$ref` lowers to a synthetic AllOf
        // whose typed branch holds the annotation (SchemaMeta::split_for_conjunction). The part-media
        // classifier must resolve the encoding through that branch exactly as it resolves the shape,
        // so both spellings of a base64 string part classify identically as application/octet-stream
        // — not text/plain for the lowered one.
        let document = json!({
            "openapi": "3.1.0",
            "components": {
                "schemas": { "Base": { "type": "string" } }
            },
            "paths": {
                "/upload": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "multipart/form-data": {
                                    "schema": {
                                        "type": "object",
                                        "properties": {
                                            "direct": { "type": "string", "contentEncoding": "binary" },
                                            "viaRef": {
                                                "$ref": "#/components/schemas/Base",
                                                "contentEncoding": "binary"
                                            }
                                        }
                                    }
                                }
                            }
                        },
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);
        let fields = model.operations[0]
            .body_plan
            .as_ref()
            .expect("body plan")
            .multipart_fields()
            .expect("multipart body");
        let field = |name: &str| {
            fields
                .iter()
                .find(|field| field.name == name)
                .expect("field")
        };
        let media = |name: &str| {
            field(name)
                .serialization
                .content_media()
                .expect("content")
                .values
                .clone()
        };
        assert_eq!(media("direct"), ["application/octet-stream"]);
        assert_eq!(media("viaRef"), media("direct"));
        // Both spellings preserve the already-encoded instance string as a text payload.
        for name in ["direct", "viaRef"] {
            assert_eq!(field_payloads(field(name)), [PayloadKind::Text]);
        }
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
    }

    #[test]
    fn multipart_wrapper_ignores_all_declared_part_headers() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/upload": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "multipart/form-data": {
                                    "schema": {
                                        "type": "object",
                                        "properties": {
                                            "ignored": { "type": "string" },
                                            "optional": { "type": "string" },
                                            "required": { "type": "string" },
                                            "implicit": { "type": "string", "contentEncoding": "binary" }
                                        }
                                    },
                                    "encoding": {
                                        "ignored": {
                                            "headers": {
                                                "Content-Type": { "schema": { "type": "string" } },
                                                "Content-Disposition": { "schema": { "type": "string" } }
                                            }
                                        },
                                        "optional": {
                                            "headers": {
                                                "Content-Transfer-Encoding": { "schema": { "enum": ["7bit", "8bit"] } }
                                            }
                                        },
                                        "required": {
                                            "headers": {
                                                "Content-Transfer-Encoding": { "required": true, "schema": { "const": "binary" } }
                                            }
                                        },
                                        "implicit": {
                                            "headers": {
                                                "Content-Transfer-Encoding": { "schema": {} }
                                            }
                                        }
                                    }
                                }
                            }
                        },
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);
        let fields = model.operations[0]
            .body_plan
            .as_ref()
            .expect("body plan")
            .multipart_fields()
            .expect("multipart body");

        for field in fields {
            assert!(!field.wrapper.wrapped);
            assert!(field.serialization.content_media().is_some());
        }
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
    }

    #[test]
    fn part_media_defaults_match_oas30_and_oas31_tables() {
        let document31 = json!({
            "openapi": "3.1.0",
            "paths": {
                "/upload": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "multipart/form-data": {
                                    "schema": {
                                        "type": "object",
                                        "properties": {
                                            "typeless": {},
                                            "finiteTypeless": { "enum": ["value"] },
                                            "encodedTypeless": { "contentEncoding": "binary" },
                                            "encoded": { "type": "string", "contentEncoding": "binary" },
                                            "object": { "type": "object" },
                                            "objects": { "type": "array", "items": { "type": "object" } },
                                            "primitive": { "type": "boolean" },
                                            "styled": { "type": "string" },
                                            "binary": { "type": "string", "format": "binary" },
                                            "binaryAllOf": { "allOf": [{ "type": "string", "format": "binary" }] }
                                        }
                                    },
                                    "encoding": {
                                        "styled": { "style": "form" },
                                        "binary": { "contentType": "application/octet-stream" },
                                        "binaryAllOf": { "contentType": "application/octet-stream" }
                                    }
                                }
                            }
                        },
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });
        let (_temp, analyzed31, config) = analyzed(
            &document31,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed31, &config, &mut sink);
        let fields = model.operations[0]
            .body_plan
            .as_ref()
            .expect("body plan")
            .multipart_fields()
            .expect("multipart body");
        // `styled` is an OAS 3.1 multipart field with an explicit `style`, so it resolves to the
        // `Style` variant rather than `Content` and is skipped here; the other properties stay
        // Content-based and are asserted below.
        let media31 = fields
            .iter()
            .filter_map(|field| {
                let media = field.serialization.content_media()?;
                Some((
                    media.values[0].as_str(),
                    media.binary_upload,
                    media.payloads[0],
                ))
            })
            .collect::<Vec<_>>();
        assert_eq!(
            media31,
            [
                ("application/octet-stream", true, PayloadKind::Binary),
                ("application/octet-stream", true, PayloadKind::Binary),
                // Schemaless 3.1 field with `contentEncoding`: the instance is the already-encoded
                // string, so it is a text payload without a CTE header, matching the typed row.
                ("application/octet-stream", false, PayloadKind::Text),
                ("application/octet-stream", false, PayloadKind::Text),
                ("application/json", false, PayloadKind::Json),
                ("application/json", false, PayloadKind::Json),
                ("text/plain", false, PayloadKind::Text),
                ("application/octet-stream", true, PayloadKind::Binary),
                ("application/octet-stream", true, PayloadKind::Binary),
            ]
        );

        let document30 = json!({
            "openapi": "3.0.3",
            "paths": {
                "/upload": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "multipart/form-data": {
                                    "schema": {
                                        "type": "object",
                                        "properties": {
                                            "binary": { "type": "string", "format": "binary" },
                                            "byte": { "type": "string", "format": "byte" },
                                            "object": { "type": "object" },
                                            "objects": { "type": "array", "items": { "type": "object" } },
                                            "primitive": { "type": "integer" }
                                        }
                                    },
                                    "encoding": {
                                        "binary": { "style": "deepObject" }
                                    }
                                }
                            }
                        },
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document30,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);
        let fields = model.operations[0]
            .body_plan
            .as_ref()
            .expect("body plan")
            .multipart_fields()
            .expect("multipart body");
        let media30 = fields
            .iter()
            .map(|field| {
                let media = field
                    .serialization
                    .content_media()
                    .expect("OAS 3.0 multipart ignores style");
                (media.values[0].as_str(), media.binary_upload)
            })
            .collect::<Vec<_>>();
        assert_eq!(
            media30,
            [
                ("application/octet-stream", true),
                ("application/octet-stream", false),
                ("application/json", false),
                ("application/json", false),
                ("text/plain", false),
            ]
        );
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
    }

    // Mirrors `BodyPlan::multipart_fields`: returns `None` for a non-urlencoded body so the `else`
    // arm is covered by a plain `is_none` assertion rather than a pipeline-running should_panic
    // test. Call sites `.expect` the Some.
    fn urlencoded_fields(body: &BodyPlan) -> Option<&[FormFieldPlan]> {
        if let BodyPlan::FormUrlencoded { fields, .. } = body {
            Some(fields)
        } else {
            None
        }
    }

    fn field_payloads(field: &FormFieldPlan) -> &[PayloadKind] {
        &field
            .serialization
            .content_media()
            .expect("content-based field")
            .payloads
    }

    #[test]
    fn scalar_part_kinds_and_decoded_types_are_for_multipart_parts_alone() {
        let content = json!({
            "schema": {
                "type": "object",
                "properties": {
                    "count": { "type": "integer" },
                    "flag": { "type": "boolean" },
                    "gone": { "type": "null" },
                    "nothing": false,
                    "maybe": { "type": ["string", "null"] },
                    "level": { "type": ["integer", "null"] }
                }
            }
        });
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/forms": {
                    "post": {
                        "requestBody": { "content": {
                            "application/x-www-form-urlencoded": content,
                            "multipart/form-data": content
                        } },
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);
        let (arms, _) = model.operations[0]
            .body_plan
            .as_ref()
            .and_then(BodyPlan::discriminated_arms)
            .expect("one arm per media type");
        let fields = |plan: &BodyPlan| {
            urlencoded_fields(plan)
                .or_else(|| plan.multipart_fields())
                .expect("a form body")
                .iter()
                .map(|field| (field.scalar, field.decoded))
                .collect::<Vec<_>>()
        };
        // A urlencoded field keeps its canonical text rule and its schema's type.
        assert_eq!(fields(&arms[0].plan), [(None, PartDecodedType::Schema); 6]);
        // A text part never decodes to `null`: one admitting only null or nothing converts no text, and a nullable one decodes without `null`.
        assert_eq!(
            fields(&arms[1].plan),
            [
                (Some(ScalarPartKind::Number), PartDecodedType::Schema),
                (Some(ScalarPartKind::Boolean), PartDecodedType::Schema),
                (Some(ScalarPartKind::Never), PartDecodedType::WithoutNull),
                (Some(ScalarPartKind::Never), PartDecodedType::Schema),
                (None, PartDecodedType::WithoutNull),
                (Some(ScalarPartKind::Number), PartDecodedType::WithoutNull),
            ]
        );
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
    }

    #[test]
    fn a_multipart_part_carried_as_bytes_keeps_its_schema_type_when_received() {
        // A typeless part admitting only null is carried as bytes, never as text, so it converts no text and keeps `null` in its type.
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/forms": {
                    "post": {
                        "requestBody": { "content": { "multipart/form-data": { "schema": {
                            "type": "object",
                            "properties": { "typeless": { "const": null } }
                        } } } },
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);
        let field = &model.operations[0]
            .body_plan
            .as_ref()
            .and_then(BodyPlan::multipart_fields)
            .expect("a multipart body")[0];
        assert!(field.is_binary_upload());
        assert_eq!(
            (field.scalar, field.decoded),
            (None, PartDecodedType::Schema)
        );
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
    }

    #[test]
    fn urlencoded_content_fields_plan_payloads_and_ignore_headers() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/forms": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "application/x-www-form-urlencoded": {
                                    "schema": {
                                        "type": "object",
                                        "properties": {
                                            "profile": {
                                                "type": "object",
                                                "properties": {
                                                    "nickname": { "type": "string" },
                                                    "age": { "type": "integer" }
                                                }
                                            },
                                            "icon": { "type": "string", "contentEncoding": "base64url" },
                                            "apiField": { "type": "object" },
                                            "leaky": { "type": "string" }
                                        }
                                    },
                                    "encoding": {
                                        "icon": { "contentType": "image/png, image/jpeg" },
                                        "apiField": { "contentType": "application/vnd.api+json" },
                                        "leaky": {
                                            "contentType": "text/plain",
                                            "headers": {
                                                "Content-Transfer-Encoding": { "schema": { "type": "string" } }
                                            }
                                        }
                                    }
                                }
                            }
                        },
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);
        let body = model.operations[0].body_plan.as_ref().expect("body plan");
        let fields = urlencoded_fields(body).expect("form-urlencoded body");
        let by_name = |name: &str| {
            fields
                .iter()
                .find(|field| field.name == name)
                .expect("field present")
        };

        // Object default → application/json → one JSON payload, unwrapped.
        let profile = by_name("profile");
        assert_eq!(field_payloads(profile), [PayloadKind::Json]);
        assert!(!profile.wrapper.wrapped);

        // OAS icon shape: two admitted media types → two text payloads, wrapped. Its base64url
        // `contentEncoding` does not add a CTE to a urlencoded body.
        let icon = by_name("icon");
        assert_eq!(field_payloads(icon), [PayloadKind::Text, PayloadKind::Text]);
        assert!(icon.wrapper.wrapped);

        // `+json` suffix classifies as JSON.
        assert_eq!(field_payloads(by_name("apiField")), [PayloadKind::Json]);

        // Encoding Object `headers` SHALL be ignored for non-multipart bodies, so the caller
        // Content-Transfer-Encoding header must not wrap the field.
        let leaky = by_name("leaky");
        assert_eq!(field_payloads(leaky), [PayloadKind::Text]);
        assert!(!leaky.wrapper.wrapped);

        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
    }

    #[test]
    fn urlencoded_array_fields_classify_payload_by_items() {
        // A urlencoded array field under a non-JSON, non-text explicit media falls back to the
        // schema shape, which for an array is decided by its (ref-resolved) items — mirroring
        // `default_part_media`. Misclassifying an array-of-objects as `text` would emit
        // `payloads: ["text"]` and blow up in `isParamValue` at runtime on every call.
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/forms": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "application/x-www-form-urlencoded": {
                                    "schema": {
                                        "type": "object",
                                        "properties": {
                                            "objs": { "type": "array", "items": { "type": "object", "properties": { "tag": { "type": "string" } } } },
                                            "strs": { "type": "array", "items": { "type": "string" } },
                                            "refs": { "type": "array", "items": { "$ref": "#/components/schemas/Thing" } },
                                            "nested": { "type": "array", "items": { "type": "array", "items": { "type": "object" } } }
                                        }
                                    },
                                    "encoding": {
                                        "objs": { "contentType": "application/octet-stream" },
                                        "strs": { "contentType": "application/octet-stream" },
                                        "refs": { "contentType": "application/octet-stream" },
                                        "nested": { "contentType": "application/octet-stream" }
                                    }
                                }
                            }
                        },
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            },
            "components": {
                "schemas": {
                    "Thing": { "type": "object", "properties": { "id": { "type": "string" } } }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);
        let fields = urlencoded_fields(model.operations[0].body_plan.as_ref().expect("body plan"))
            .expect("form-urlencoded body");
        let payloads = |name: &str| -> Vec<PayloadKind> {
            field_payloads(
                fields
                    .iter()
                    .find(|field| field.name == name)
                    .expect("field"),
            )
            .to_vec()
        };
        assert_eq!(payloads("objs"), [PayloadKind::Json]);
        assert_eq!(payloads("strs"), [PayloadKind::Text]);
        assert_eq!(payloads("refs"), [PayloadKind::Json]);
        assert_eq!(payloads("nested"), [PayloadKind::Json]);
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
    }

    #[test]
    fn urlencoded_json_id_field_is_json_payload() {
        // A string field with `contentType: application/json` is JSON-serialized (quotes kept on the
        // wire), so the JSON media branch wins over the string schema shape.
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/forms": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "application/x-www-form-urlencoded": {
                                    "schema": {
                                        "type": "object",
                                        "properties": {
                                            "id": { "type": "string" }
                                        }
                                    },
                                    "encoding": {
                                        "id": { "contentType": "application/json" }
                                    }
                                }
                            }
                        },
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);
        let fields = urlencoded_fields(model.operations[0].body_plan.as_ref().expect("body plan"))
            .expect("form-urlencoded body");
        assert_eq!(field_payloads(&fields[0]), [PayloadKind::Json]);
        assert!(!fields[0].wrapper.wrapped);
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
    }

    #[test]
    fn urlencoded_content_flows_for_3_0() {
        // The content path is version-agnostic: a 3.0 object field defaults to application/json.
        let document = json!({
            "openapi": "3.0.3",
            "paths": {
                "/forms": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "application/x-www-form-urlencoded": {
                                    "schema": {
                                        "type": "object",
                                        "properties": {
                                            "profile": {
                                                "type": "object",
                                                "properties": {
                                                    "nickname": { "type": "string" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        },
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);
        let fields = urlencoded_fields(model.operations[0].body_plan.as_ref().expect("body plan"))
            .expect("form-urlencoded body");
        assert_eq!(field_payloads(&fields[0]), [PayloadKind::Json]);
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
    }

    #[test]
    fn urlencoded_media_classifies_by_essence_not_full_value() {
        // A parameterized `application/json; charset=utf-8` is JSON on the wire; keying on the full
        // canonical value would fall through to the string schema fallback and ship the field
        // unquoted (silent wire corruption). Essence classification routes it to JSON.
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/forms": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "application/x-www-form-urlencoded": {
                                    "schema": {
                                        "type": "object",
                                        "properties": {
                                            "jsonish": { "type": "string" },
                                            "textish": { "type": "string" }
                                        }
                                    },
                                    "encoding": {
                                        "jsonish": { "contentType": "application/json; charset=utf-8" },
                                        "textish": { "contentType": "text/plain; charset=utf-8" }
                                    }
                                }
                            }
                        },
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);
        let fields = urlencoded_fields(model.operations[0].body_plan.as_ref().expect("body plan"))
            .expect("form-urlencoded body");
        let payloads = |name: &str| -> &[PayloadKind] {
            field_payloads(
                fields
                    .iter()
                    .find(|field| field.name == name)
                    .expect("field"),
            )
        };
        assert_eq!(payloads("jsonish"), [PayloadKind::Json]);
        assert_eq!(payloads("textish"), [PayloadKind::Text]);
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
    }

    #[test]
    fn form_media_classifiers_survive_ref_cyclic_array_schemas() {
        // A schema-position ref cycle through array items is accepted by the loader; the media
        // classifiers must not recurse it until the stack overflows and aborts the host process
        // (SIGABRT). Both a self-cycle (`Tree`) and a two-hop cycle (`A`↔`B`) are placed in a
        // urlencoded and a multipart body — every classifier path is exercised. A revisit resolves
        // to the terminal fallback, so classification stays deterministic.
        let document = json!({
            "openapi": "3.1.0",
            "components": {
                "schemas": {
                    "Tree": { "type": "array", "items": { "$ref": "#/components/schemas/Tree" } },
                    "A": { "type": "array", "items": { "$ref": "#/components/schemas/B" } },
                    "B": { "type": "array", "items": { "$ref": "#/components/schemas/A" } }
                }
            },
            "paths": {
                "/forms": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "application/x-www-form-urlencoded": {
                                    "schema": {
                                        "type": "object",
                                        "properties": {
                                            "tree": { "$ref": "#/components/schemas/Tree" },
                                            "pair": { "$ref": "#/components/schemas/A" }
                                        }
                                    }
                                },
                                "multipart/form-data": {
                                    "schema": {
                                        "type": "object",
                                        "properties": {
                                            "tree": { "$ref": "#/components/schemas/Tree" },
                                            "pair": { "$ref": "#/components/schemas/A" }
                                        }
                                    }
                                }
                            }
                        },
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });
        let (_temp, analyzed, config, _sink) = analyzed_with_diagnostics(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        // Reaching this line without a stack overflow is the assertion; the arms classify
        // deterministically via the terminal fallback.
        let model = build_client_model(&analyzed, &config, &mut sink);
        assert!(model.operations[0].body_plan.is_some());
    }

    /// Set in the child process `in_child_process` starts, so the child runs the test body instead of spawning another child.
    const CHILD_PROCESS_ENV: &str = "OASTS_CLIENT_MODEL_CHILD_TEST";

    /// Runs `body` in a child process running only the test `name`, so a stack overflow, which aborts the whole process rather than panicking, fails this one test instead of ending the suite.
    fn in_child_process(name: &str, body: impl FnOnce()) {
        if std::env::var_os(CHILD_PROCESS_ENV).is_some() {
            body();
            return;
        }
        let test = format!("client_model::tests::{name}");
        let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args([test.as_str(), "--exact", "--test-threads=1"])
            .env(CHILD_PROCESS_ENV, "1")
            .output()
            .expect("child test process");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("test result: ok. 1 passed"),
            "child test {test} failed with {}\nstdout:\n{stdout}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// The client model of a document whose components declare `S`, a schema that is only an `allOf` of a reference to itself, `A`, the same through `anyOf`, `E`, the same beside a `contentEncoding` branch, `T`, an array of itself, `U` and `V`, arrays of each other, `WE`, an array whose items are an encoded `allOf` of `WE`, and `X` and `Y`, an encoded array of `Y` and an encoded `allOf` of `X` and an object, with every diagnostic loading and planning reported.
    fn cyclic_composition_model(
        version: &str,
        operation: Value,
    ) -> (ClientModel, Vec<(&'static str, Severity, String)>) {
        let document = json!({
            "openapi": version,
            "info": { "title": "cycles", "version": "1" },
            "components": {
                "schemas": {
                    "S": { "allOf": [{ "$ref": "#/components/schemas/S" }] },
                    "A": { "anyOf": [{ "$ref": "#/components/schemas/A" }] },
                    "E": {
                        "allOf": [
                            { "$ref": "#/components/schemas/E" },
                            { "contentEncoding": "base64" }
                        ]
                    },
                    "T": { "type": "array", "items": { "$ref": "#/components/schemas/T" } },
                    "U": { "type": "array", "items": { "$ref": "#/components/schemas/V" } },
                    "V": { "type": "array", "items": { "$ref": "#/components/schemas/U" } },
                    "WE": {
                        "type": "array",
                        "items": {
                            "allOf": [{ "$ref": "#/components/schemas/WE" }],
                            "contentEncoding": "base64"
                        }
                    },
                    "X": {
                        "type": "array",
                        "items": { "$ref": "#/components/schemas/Y" },
                        "contentEncoding": "base64"
                    },
                    "Y": {
                        "allOf": [{ "$ref": "#/components/schemas/X" }, { "type": "object" }],
                        "contentEncoding": "base64"
                    }
                }
            },
            "paths": { "/d": { "post": operation } }
        });
        let (_temp, analyzed, config, mut sink) = analyzed_with_diagnostics(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let model = build_client_model(&analyzed, &config, &mut sink);
        let diagnostics = sink
            .as_slice()
            .iter()
            .map(|diagnostic| {
                (
                    diagnostic.code,
                    diagnostic.severity,
                    diagnostic.message.clone(),
                )
            })
            .collect();
        (model, diagnostics)
    }

    fn form_data_operation(property: Value, encoding: Value) -> Value {
        json!({
            "operationId": "cycD",
            "requestBody": {
                "content": {
                    "multipart/form-data": {
                        "schema": { "type": "object", "properties": { "p": property } },
                        "encoding": encoding
                    }
                }
            },
            "responses": { "204": { "description": "ok" } }
        })
    }

    /// The `(values, payloads, binary_upload)` the plan of field `p` of a by-name multipart body takes.
    fn field_p_media(model: &ClientModel) -> (Vec<String>, Vec<PayloadKind>, bool) {
        let fields = model.operations[0]
            .body_plan
            .as_ref()
            .and_then(BodyPlan::multipart_fields)
            .expect("multipart body");
        let field = fields
            .iter()
            .find(|field| field.name == "p")
            .expect("field p");
        let media = field.serialization.content_media().expect("content field");
        (
            media.values.clone(),
            media.payloads.clone(),
            media.binary_upload,
        )
    }

    /// The `(values, payloads)` one slot of a positional body is planned with.
    fn slot_media(slot: &PositionalPartPlan) -> (Vec<String>, Vec<PayloadKind>) {
        let media = slot
            .value
            .serialization
            .content_media()
            .expect("content slot");
        (media.values.clone(), media.payloads.clone())
    }

    fn positional_parts(model: &ClientModel) -> &PositionalPartsPlan {
        model.operations[0]
            .body_plan
            .as_ref()
            .and_then(BodyPlan::positional_parts)
            .expect("a body encoded by position")
            .1
    }

    #[test]
    fn a_form_data_part_whose_schema_cycles_through_all_of_is_planned_in_3_0_and_3_1() {
        // `S` resolves to an `allOf` whose only branch refers back to `S`: before the composition walks kept the targets they were inside, finding the part's `contentEncoding` recursed until the stack overflowed and aborted the process.
        in_child_process(
            "a_form_data_part_whose_schema_cycles_through_all_of_is_planned_in_3_0_and_3_1",
            || {
                for version in ["3.0.3", "3.1.1"] {
                    let (model, diagnostics) = cyclic_composition_model(
                        version,
                        form_data_operation(json!({ "$ref": "#/components/schemas/S" }), json!({})),
                    );
                    assert_eq!(diagnostics, [], "{version}");
                    // No type, no encoding and no object shape: the default table's text/plain.
                    assert_eq!(
                        field_p_media(&model),
                        (
                            vec!["text/plain".to_owned()],
                            vec![PayloadKind::Text],
                            false
                        ),
                        "{version}"
                    );
                }
            },
        );
    }

    #[test]
    fn a_positional_part_whose_schema_cycles_through_all_of_is_planned() {
        in_child_process(
            "a_positional_part_whose_schema_cycles_through_all_of_is_planned",
            || {
                let positional = |schema: Value| {
                    cyclic_composition_model(
                        "3.2.0",
                        json!({
                            "operationId": "cycD",
                            "requestBody": {
                                "content": { "multipart/mixed": { "schema": schema } }
                            },
                            "responses": { "204": { "description": "ok" } }
                        }),
                    )
                };
                let (model, diagnostics) = positional(json!({
                    "type": "array",
                    "prefixItems": [{ "$ref": "#/components/schemas/S" }]
                }));
                assert_eq!(diagnostics, []);
                let parts = positional_parts(&model);
                assert_eq!(parts.prefix.len(), 1);
                assert_eq!(
                    slot_media(&parts.prefix[0]),
                    (vec!["text/plain".to_owned()], vec![PayloadKind::Text])
                );
                assert_eq!(parts.rest, None);
                assert_eq!(parts.required, 1);

                let (model, diagnostics) = positional(json!({
                    "type": "array",
                    "items": { "$ref": "#/components/schemas/S" }
                }));
                assert_eq!(diagnostics, []);
                let parts = positional_parts(&model);
                assert_eq!(parts.prefix, []);
                assert_eq!(
                    slot_media(parts.rest.as_ref().expect("rest slot")),
                    (vec!["text/plain".to_owned()], vec![PayloadKind::Text])
                );
                assert_eq!(parts.required, 0);
            },
        );
    }

    #[test]
    fn a_cyclic_part_declared_with_only_byte_media_is_an_upload() {
        // Checking for `format: binary` through the conjunction, then for `format: byte` on the binary-only path, each walk the same cycle.
        in_child_process(
            "a_cyclic_part_declared_with_only_byte_media_is_an_upload",
            || {
                let (model, diagnostics) = cyclic_composition_model(
                    "3.1.1",
                    form_data_operation(
                        json!({ "$ref": "#/components/schemas/S" }),
                        json!({ "p": { "contentType": "image/png" } }),
                    ),
                );
                assert_eq!(diagnostics, []);
                assert_eq!(
                    field_p_media(&model),
                    (
                        vec!["image/png".to_owned()],
                        vec![PayloadKind::Binary],
                        true
                    )
                );
            },
        );
    }

    #[test]
    fn a_cyclic_part_with_a_content_encoding_defaults_to_octet_stream() {
        // With a `contentEncoding` found, the default media walks the conjunction's branches; the branch referring back to `E` is an unresolvable ref there, whose default is application/octet-stream.
        in_child_process(
            "a_cyclic_part_with_a_content_encoding_defaults_to_octet_stream",
            || {
                let (model, diagnostics) = cyclic_composition_model(
                    "3.1.1",
                    form_data_operation(json!({ "$ref": "#/components/schemas/E" }), json!({})),
                );
                assert_eq!(diagnostics, []);
                assert_eq!(
                    field_p_media(&model),
                    (
                        vec!["application/octet-stream".to_owned()],
                        vec![PayloadKind::Text],
                        false
                    )
                );
            },
        );
    }

    #[test]
    fn a_cyclic_content_disposition_schema_is_not_known_to_admit_the_part_name() {
        in_child_process(
            "a_cyclic_content_disposition_schema_is_not_known_to_admit_the_part_name",
            || {
                for (component, combinator) in [("S", "allOf"), ("A", "anyOf")] {
                    let (_, diagnostics) = cyclic_composition_model(
                        "3.1.1",
                        form_data_operation(
                            json!({ "type": "string" }),
                            json!({
                                "p": {
                                    "headers": {
                                        "Content-Disposition": {
                                            "schema": { "$ref": format!("#/components/schemas/{component}") }
                                        }
                                    }
                                }
                            }),
                        ),
                    );
                    assert_eq!(
                        diagnostics,
                        [(
                            "OASTS5103",
                            Severity::Error,
                            "declared Content-Disposition for field 'p' does not admit the encoder-owned value".to_owned()
                        )],
                        "{combinator}"
                    );
                }
            },
        );
    }

    #[test]
    fn a_response_part_whose_schema_cycles_through_all_of_decodes_as_text() {
        in_child_process(
            "a_response_part_whose_schema_cycles_through_all_of_decodes_as_text",
            || {
                let (model, diagnostics) = cyclic_composition_model(
                    "3.1.1",
                    json!({
                        "operationId": "cycD",
                        "responses": {
                            "200": {
                                "description": "ok",
                                "content": {
                                    "multipart/form-data": {
                                        "schema": {
                                            "type": "object",
                                            "properties": {
                                                "p": { "$ref": "#/components/schemas/S" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }),
                );
                assert_eq!(diagnostics, []);
                let plan = model.operations[0].response_table[0].media[0]
                    .multipart
                    .as_ref()
                    .and_then(MultipartResponsePlan::as_named)
                    .expect("a by-name multipart response plan");
                let parts = plan
                    .parts
                    .iter()
                    .map(|part| (part.name.as_str(), part.shape.payload, part.shape.repeated))
                    .collect::<Vec<_>>();
                assert_eq!(parts, [("p", MultipartResponsePayload::Text, false)]);
            },
        );
    }

    #[test]
    fn a_ref_cycle_through_array_items_ends_at_the_array_fallback_or_the_array_row() {
        // A ref cycle through an array's items ends where `visited` refuses the item again, at an array's text/plain fallback, or at the OAS 3.2 `array` row for an array inside a part: below a `$ref` item the walk re-enters the schemas above it, and an inline item re-entered under a changed `nested` is followed too.
        in_child_process(
            "a_ref_cycle_through_array_items_ends_at_the_array_fallback_or_the_array_row",
            || {
                let text = (
                    vec!["text/plain".to_owned()],
                    vec![PayloadKind::Text],
                    false,
                );
                let json = (
                    vec!["application/json".to_owned()],
                    vec![PayloadKind::Json],
                    false,
                );
                let reference = |component: &str| json!({ "$ref": format!("#/components/schemas/{component}") });
                for (version, property, expected) in [
                    ("3.0.3", reference("T"), &text),
                    ("3.1.1", reference("T"), &text),
                    ("3.0.3", reference("U"), &text),
                    ("3.1.1", reference("U"), &text),
                    ("3.2.0", reference("T"), &json),
                    ("3.2.0", reference("WE"), &json),
                    // `Y`'s branch back to `X` is reached below the `$ref` item `Y` and under the same `nested` and `encoding` as `X` was entered, and is followed as before, to the text/plain of an array whose item ref was already visited, so the object branch decides.
                    (
                        "3.1.1",
                        json!({ "type": "array", "items": reference("X") }),
                        &json,
                    ),
                ] {
                    let label = format!("{version} {property}");
                    let (model, diagnostics) =
                        cyclic_composition_model(version, form_data_operation(property, json!({})));
                    assert_eq!(diagnostics, [], "{label}");
                    assert_eq!(&field_p_media(&model), expected, "{label}");
                }

                let urlencoded = |encoding: Value| {
                    cyclic_composition_model(
                        "3.2.0",
                        json!({
                            "operationId": "cycE",
                            "requestBody": {
                                "content": {
                                    "application/x-www-form-urlencoded": {
                                        "schema": {
                                            "type": "object",
                                            "properties": { "t": { "$ref": "#/components/schemas/T" } }
                                        },
                                        "encoding": encoding
                                    }
                                }
                            },
                            "responses": { "204": { "description": "ok" } }
                        }),
                    )
                };
                let (model, diagnostics) = urlencoded(json!({}));
                assert_eq!(diagnostics, []);
                let fields = model.operations[0]
                    .body_plan
                    .as_ref()
                    .and_then(urlencoded_fields)
                    .expect("urlencoded body");
                assert_eq!(
                    fields[0]
                        .serialization
                        .content_media()
                        .map(|media| media.payloads.clone()),
                    Some(vec![PayloadKind::Json])
                );
                let (_, diagnostics) = urlencoded(json!({ "t": { "contentType": "text/plain" } }));
                assert_eq!(
                    diagnostics,
                    [(
                        "OASTS5108",
                        Severity::Error,
                        "form field 't' declares a text media type but its schema is an object; use application/json (or a *+json media type) for structured urlencoded values".to_owned()
                    )]
                );
            },
        );
    }

    #[test]
    fn a_schema_reached_twice_without_a_cycle_is_walked_both_times() {
        // Both branches refer to `D`, whose enum admits the name the encoder writes; the second visit is no cycle, so the conjunction admits the value and nothing is reported.
        let document = json!({
            "openapi": "3.1.1",
            "info": { "title": "diamond", "version": "1" },
            "components": {
                "schemas": {
                    "D": { "type": "string", "enum": ["form-data; name=\"p\""] }
                }
            },
            "paths": {
                "/d": {
                    "post": form_data_operation(
                        json!({ "type": "string" }),
                        json!({
                            "p": {
                                "headers": {
                                    "Content-Disposition": {
                                        "schema": {
                                            "allOf": [
                                                { "$ref": "#/components/schemas/D" },
                                                { "$ref": "#/components/schemas/D" }
                                            ]
                                        }
                                    }
                                }
                            }
                        }),
                    )
                }
            }
        });
        let (_temp, analyzed, config, mut sink) = analyzed_with_diagnostics(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let model = build_client_model(&analyzed, &config, &mut sink);
        assert_eq!(diagnostic_codes(&sink), []);
        assert_eq!(
            field_p_media(&model),
            (
                vec!["text/plain".to_owned()],
                vec![PayloadKind::Text],
                false
            )
        );
    }

    #[test]
    fn credential_headers_follow_effective_reachable_security() {
        let document = json!({
            "openapi": "3.1.0",
            "security": [{ "root": [] }],
            "components": {
                "securitySchemes": {
                    "root": { "type": "apiKey", "in": "header", "name": "X-Root" },
                    "first": { "type": "apiKey", "in": "header", "name": "X-Key" },
                    "second": { "type": "apiKey", "in": "header", "name": "x-key" },
                    "query": { "type": "apiKey", "in": "query", "name": "key" }
                }
            },
            "paths": {
                "/security": {
                    "get": {
                        "security": [{ "first": [] }, { "second": [] }, { "query": [] }],
                        "responses": { "200": { "description": "ok" } }
                    }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);

        assert_eq!(
            model.operations[0].credential_headers,
            ["authorization", "x-key"]
        );
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
    }

    /// A positional part carries one whole item of the body array (OAS 3.2 §4.14.5.2), so an array value is one part, where by name it is one part per element (§4.14.5.1).
    #[test]
    fn a_positional_part_carries_a_whole_array_value() {
        let ir = Ir::default();
        let projector = PrimitiveDomainProjector::new(&ir);
        let array = |items: SchemaNode| SchemaNode::Array {
            items: Box::new(items),
            finite: None,
            meta: test_meta("/array"),
        };
        let strings = array(test_primitive(PrimitiveType::String, "/array/items"));
        let uploads = array(SchemaNode::Primitive {
            ty: PrimitiveType::String,
            format: Some("binary".to_owned()),
            enum_values: None,
            const_value: None,
            meta: test_meta("/array/items"),
        });
        let anys = array(SchemaNode::Any {
            meta: test_meta("/array/items"),
        });
        let by_both = |classify: &dyn Fn(PartPosition) -> String| {
            (
                classify(PartPosition::ByName),
                classify(PartPosition::ByPosition),
            )
        };

        assert_eq!(
            by_both(&|position| format!(
                "{:?}",
                content_payload_kind(
                    &strings,
                    "application/octet-stream",
                    position,
                    &projector,
                    &mut HashSet::new()
                )
            )),
            ("Text".to_owned(), "Json".to_owned())
        );
        assert_eq!(
            by_both(&|position| explicit_binary_upload(
                &uploads,
                position,
                &projector,
                &mut HashSet::new(),
                &mut HashSet::new()
            )
            .to_string()),
            ("true".to_owned(), "false".to_owned())
        );
        assert_eq!(
            by_both(
                &|position| meta_source(part_schema(&anys, position, &projector))
                    .json_pointer
                    .clone()
            ),
            ("/array/items".to_owned(), "/array".to_owned())
        );
        assert_eq!(
            by_both(&|position| format!(
                "{:?}",
                default_part_media(
                    &strings,
                    OasVersion::V3_2,
                    position,
                    &projector,
                    &mut HashSet::new()
                )
            )),
            (
                "(\"text/plain\", false)".to_owned(),
                "(\"application/json\", false)".to_owned()
            )
        );
        let shape = |schema: &SchemaNode, declared: Option<&[String]>, position| {
            let encoding = declared.map(|declared| EncodingObject {
                content_type: Some(declared.to_vec()),
                headers: Vec::new(),
                style: None,
                explode: None,
                allow_reserved: false,
                allow_reserved_explicit: false,
                encodings: Vec::new(),
                prefix_encodings: Vec::new(),
                item_encoding: None,
                source: SourceRef::default(),
            });
            let (shape, refused) = multipart_response_shape(
                schema,
                encoding.as_ref(),
                OasVersion::V3_2,
                (position, FieldFraming::ByName),
                &projector,
                "",
                &mut DiagnosticSink::new(),
            );
            format!(
                "{:?} repeated={} refused={refused:?}",
                shape.payload, shape.repeated
            )
        };
        assert_eq!(
            by_both(&|position| shape(&strings, None, position)),
            (
                "Text repeated=true refused=None".to_owned(),
                "Json repeated=false refused=None".to_owned()
            )
        );
        let png = ["image/png".to_owned()];
        assert_eq!(
            by_both(&|position| shape(&anys, Some(&png), position)),
            (
                "Binary repeated=true refused=None".to_owned(),
                "Json repeated=false refused=None".to_owned()
            )
        );
    }

    #[test]
    fn client_model_helper_edges_are_total() {
        let empty_ir = Ir::default();
        let projector = PrimitiveDomainProjector::new(&empty_ir);
        assert!(build_body_plan(&[], &projector).is_none());
        let any_media = classifier_media("multipart/form-data", false);
        assert!(form_fields(&any_media, FieldFraming::ByName, &projector).is_empty());
        let mut diagnostic_sink = DiagnosticSink::new();
        diagnose_form_media(
            &any_media,
            None,
            &projector,
            DeepObjectEncoding::Strict,
            MemberChecks::Called,
            &mut diagnostic_sink,
        );
        assert_eq!(diagnostic_sink.as_slice().len(), 1);
        // `classifier_media` carries no schema, which is a valid Media Type Object — so this is the
        // unconstrained warning, not the refusal a schema contradicting the encoding would earn.
        assert_eq!(
            diagnostic_sink.as_slice()[0].code,
            CODE_FORM_SCHEMA_UNCONSTRAINED
        );
        assert_eq!(diagnostic_sink.as_slice()[0].severity, Severity::Warning);
        assert!(!invalid_style_combination(
            ParamLocation::Cookie,
            ParamStyle::Form,
            false,
            Projection::Known(Domain::STRING),
            DeepObjectEncoding::Strict,
        ));
        assert!(invalid_style_combination(
            ParamLocation::Cookie,
            ParamStyle::Simple,
            false,
            Projection::Known(Domain::STRING),
            DeepObjectEncoding::Strict,
        ));
        assert!(!invalid_style_combination(
            ParamLocation::Query,
            ParamStyle::DeepObject,
            true,
            Projection::Unsupported,
            DeepObjectEncoding::Strict,
        ));

        let unresolved = SchemaNode::Ref {
            target: SchemaRef {
                source_id: "missing.json".to_owned(),
                json_pointer: "/Missing".to_owned(),
            },
            meta: test_meta("/unresolved"),
        };
        assert_eq!(
            default_part_media(
                &unresolved,
                OasVersion::V3_1,
                PartPosition::ByName,
                &projector,
                &mut HashSet::new()
            ),
            ("application/octet-stream", false)
        );
        let object_composition = SchemaNode::AllOf {
            branches: vec![
                SchemaNode::Any {
                    meta: test_meta("/any"),
                },
                SchemaNode::Object {
                    properties: Vec::new(),
                    additional_properties: crate::ir::AdditionalProperties::Allowed(None),
                    dependent_required: Vec::new(),
                    finite: None,
                    extra_required: Vec::new(),
                    meta: test_meta("/object"),
                },
            ],
            meta: test_meta("/composition"),
        };
        assert_eq!(
            default_part_media(
                &object_composition,
                OasVersion::V3_1,
                PartPosition::ByName,
                &projector,
                &mut HashSet::new()
            ),
            ("application/json", false)
        );

        assert_eq!(response_status_name(&ResponseStatus::Default), "default");
        assert_eq!(
            response_sort_key(&ResponseStatus::Exact("bad".to_owned())),
            (0, u16::MAX)
        );
        assert_eq!(
            response_sort_key(&ResponseStatus::Range(String::new())),
            (1, u16::MAX)
        );
        let located = SourceRef {
            source_id: "openapi.json".to_owned(),
            json_pointer: "/located".to_owned(),
            line: Some(7),
            col: Some(9),
        };
        let diagnostic = source_diagnostic("OASTS5004", "located", &located, Severity::Error);
        assert_eq!((diagnostic.line, diagnostic.col), (Some(7), Some(9)));

        let string = test_primitive(PrimitiveType::String, "/string");
        let tuple = SchemaNode::Tuple {
            prefix_items: Vec::new(),
            rest: crate::ir::TupleRest::Allowed,
            finite: None,
            meta: test_meta("/tuple"),
        };
        assert_eq!(
            schema_admits_string(&tuple, "x", &projector, &mut HashSet::new()),
            Some(false)
        );
        assert!(string_constraints_admit(None, None, "x"));
        assert!(string_constraints_admit(
            Some(&[json!("y"), json!("x")]),
            None,
            "x"
        ));
        assert!(!string_constraints_admit(Some(&[json!("y")]), None, "x"));
        assert!(!string_constraints_admit(
            Some(&[json!("x")]),
            Some(&json!("y")),
            "x"
        ));
        assert_eq!(
            schema_admits_string(
                &SchemaNode::Unknown {
                    reason: "test".to_owned(),
                    meta: test_meta("/unknown"),
                },
                "x",
                &projector,
                &mut HashSet::new(),
            ),
            None
        );
        assert_eq!(finite_string_values(&tuple, &projector), None);
        assert_eq!(finite_string_values(&string, &projector), None);
        assert_eq!(
            finite_string_values(
                &SchemaNode::Ref {
                    target: SchemaRef {
                        source_id: "missing.json".to_owned(),
                        json_pointer: "/missing".to_owned(),
                    },
                    meta: test_meta("/missing-ref"),
                },
                &projector,
            ),
            None
        );
        let finite = SchemaNode::Finite {
            enum_values: Some(vec![json!("x"), json!("y")]),
            const_value: Some(json!("x")),
            meta: test_meta("/finite"),
        };
        assert_eq!(
            finite_string_values(&finite, &projector),
            Some(vec!["x".to_owned()])
        );
        assert_eq!(
            projector.project(&finite),
            Projection::Known(Domain::STRING)
        );
        let bad_const = SchemaNode::Finite {
            enum_values: None,
            const_value: Some(json!(1)),
            meta: test_meta("/bad-const"),
        };
        assert_eq!(
            finite_string_values(&bad_const, &projector),
            Some(Vec::new())
        );
        let any_of = SchemaNode::AnyOf {
            branches: vec![
                test_primitive(PrimitiveType::Integer, "/integer"),
                string.clone(),
            ],
            discriminator: None,
            meta: test_meta("/any-of"),
        };
        let all_of = SchemaNode::AllOf {
            branches: vec![
                SchemaNode::Any {
                    meta: test_meta("/open"),
                },
                string,
            ],
            meta: test_meta("/all-of"),
        };
        assert_eq!(
            schema_admits_string(&any_of, "x", &projector, &mut HashSet::new()),
            Some(true)
        );
        assert_eq!(
            schema_admits_string(&all_of, "x", &projector, &mut HashSet::new()),
            Some(true)
        );

        let all_json_types = SchemaNode::Finite {
            enum_values: Some(vec![
                Value::Null,
                json!(true),
                json!(1),
                json!("x"),
                json!([]),
                json!({}),
            ]),
            const_value: None,
            meta: test_meta("/all-json-types"),
        };
        assert_eq!(
            projector.project(&all_json_types),
            Projection::Known(Domain::FULL)
        );
        let contradictory_primitive = SchemaNode::Primitive {
            ty: PrimitiveType::String,
            format: None,
            enum_values: None,
            const_value: Some(json!(1)),
            meta: test_meta("/contradictory-primitive"),
        };
        assert_eq!(
            projector.project(&contradictory_primitive),
            Projection::Known(Domain::EMPTY)
        );
        let nullable_constant = SchemaNode::Primitive {
            ty: PrimitiveType::String,
            format: None,
            enum_values: None,
            const_value: Some(json!("value")),
            meta: SchemaMeta {
                nullable: true,
                ..test_meta("/nullable-constant")
            },
        };
        assert_eq!(
            projector.project(&nullable_constant),
            Projection::Known(Domain::STRING)
        );
        let nullable_object = SchemaNode::Object {
            properties: Vec::new(),
            additional_properties: crate::ir::AdditionalProperties::Allowed(None),
            dependent_required: Vec::new(),
            finite: None,
            extra_required: Vec::new(),
            meta: SchemaMeta {
                nullable: true,
                ..test_meta("/nullable-object")
            },
        };
        assert_eq!(
            projector.project(&nullable_object),
            Projection::Known(Domain::OBJECT.union(Domain::NULL))
        );
        assert_eq!(
            projector.project(&test_primitive(PrimitiveType::Null, "/null")),
            Projection::Known(Domain::NULL)
        );
        let nullable_string = SchemaNode::Primitive {
            ty: PrimitiveType::String,
            format: None,
            enum_values: None,
            const_value: None,
            meta: SchemaMeta {
                nullable: true,
                ..test_meta("/nullable-string")
            },
        };
        assert_eq!(
            projector.project(&nullable_string),
            Projection::Known(Domain::STRING.union(Domain::NULL))
        );
        assert_eq!(
            union_projection(Projection::Unsupported, Projection::Known(Domain::STRING)),
            Projection::Unsupported
        );
        assert_eq!(
            intersect_projection(Projection::Unsupported, Projection::Known(Domain::STRING)),
            Projection::Unsupported
        );

        let cycle_ir = Ir {
            schemas: vec![
                NamedSchema {
                    name: "A".to_owned(),
                    schema: SchemaNode::Ref {
                        target: SchemaRef {
                            source_id: "openapi.json".to_owned(),
                            json_pointer: "/B".to_owned(),
                        },
                        meta: test_meta("/A"),
                    },
                    source: SourceRef::new("openapi.json", "/A"),
                },
                NamedSchema {
                    name: "B".to_owned(),
                    schema: SchemaNode::Ref {
                        target: SchemaRef {
                            source_id: "openapi.json".to_owned(),
                            json_pointer: "/A".to_owned(),
                        },
                        meta: test_meta("/B"),
                    },
                    source: SourceRef::new("openapi.json", "/B"),
                },
            ],
            ..Ir::default()
        };
        let cycle_projector = PrimitiveDomainProjector::new(&cycle_ir);
        assert_eq!(
            cycle_projector.project(&cycle_ir.schemas[0].schema),
            Projection::Known(Domain::FULL)
        );
        assert!(
            cycle_projector
                .resolve_schema(&cycle_ir.schemas[0].schema)
                .is_none()
        );

        let schemes = vec![
            NamedSecurityScheme {
                name: "http".to_owned(),
                kind: SecKind::Http {
                    scheme: "bearer".to_owned(),
                    bearer_format: None,
                },
                deprecated: false,
                source: SourceRef::new("openapi.json", "/http"),
            },
            NamedSecurityScheme {
                name: "mutual".to_owned(),
                kind: SecKind::MutualTls,
                deprecated: false,
                source: SourceRef::new("openapi.json", "/mutual"),
            },
            NamedSecurityScheme {
                name: "other".to_owned(),
                kind: SecKind::Other,
                deprecated: false,
                source: SourceRef::new("openapi.json", "/other"),
            },
        ];
        assert!(security_wire_key(&schemes[1]).is_none());
        let ir = Ir {
            security_schemes: schemes,
            ..Ir::default()
        };
        let operation = Operation {
            method: "get".to_owned(),
            method_kind: crate::ir::MethodKind::Fixed(crate::ir::FixedMethod::Plain),
            path_template: Vec::new(),
            tags: Vec::new(),
            path: None,
            operation_id: None,
            summary: None,
            description: None,
            deprecated: false,
            external_docs: None,
            parameters: Vec::new(),
            querystring: None,
            request_body: None,
            responses: Vec::new(),
            callbacks: Vec::new(),
            servers: Vec::new(),
            security: None,
            source: SourceRef::new("openapi.json", "/operation"),
        };
        let security = vec![
            vec![
                ("mutual".to_owned(), Vec::new()),
                ("other".to_owned(), Vec::new()),
            ],
            vec![
                ("http".to_owned(), Vec::new()),
                ("mutual".to_owned(), Vec::new()),
            ],
        ];
        let mut sink = DiagnosticSink::new();
        let schemes = index_security_schemes(&ir);
        let plan = plan_auth(&operation, &security, &schemes, OasVersion::V3_1, &mut sink);
        assert_eq!(
            plan,
            vec![
                vec![AuthSchemeUse {
                    name: "mutual".to_owned(),
                    kind: AuthKind::MutualTls,
                    scopes: Vec::new(),
                }],
                vec![
                    AuthSchemeUse {
                        name: "http".to_owned(),
                        kind: AuthKind::Bearer,
                        scopes: Vec::new(),
                    },
                    AuthSchemeUse {
                        name: "mutual".to_owned(),
                        kind: AuthKind::MutualTls,
                        scopes: Vec::new(),
                    },
                ],
            ]
        );
        assert_eq!(
            sink.as_slice()
                .iter()
                .filter(|diagnostic| diagnostic.code == "OASTS5401")
                .count(),
            1
        );
    }

    #[test]
    fn literal_base_url_and_body_plan_variant_accessors_are_modeled() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/body": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "application/octet-stream": { "schema": { "type": "string" } }
                            }
                        },
                        "responses": { "200": { "description": "ok" } }
                    }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({
                "authEnforcement": "types",
                "baseUrl": { "source": "literal", "value": "https://literal.example.test" }
            }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);

        assert_eq!(
            model.operations[0].base_url,
            BaseUrlPlan::Literal {
                value: "https://literal.example.test".to_owned()
            }
        );
        assert!(matches!(
            model.operations[0].body_plan,
            Some(BodyPlan::TopLevelBinary { .. })
        ));
    }

    #[test]
    fn delimited_style_domains_allow_one_nullable_collection_kind() {
        for (domain, space_invalid, pipe_invalid, deep_invalid) in [
            (Domain::ARRAY, false, false, true),
            (Domain::ARRAY.union(Domain::NULL), false, false, true),
            (Domain::OBJECT, false, false, false),
            (Domain::OBJECT.union(Domain::NULL), false, false, false),
            (Domain::ARRAY.union(Domain::OBJECT), true, true, true),
            (Domain::STRING, true, true, true),
        ] {
            for (style, explode, expected) in [
                (ParamStyle::SpaceDelimited, false, space_invalid),
                (ParamStyle::PipeDelimited, false, pipe_invalid),
                (ParamStyle::DeepObject, true, deep_invalid),
            ] {
                assert_eq!(
                    invalid_style_combination(
                        ParamLocation::Query,
                        style,
                        explode,
                        Projection::Known(domain),
                        DeepObjectEncoding::Strict,
                    ),
                    expected,
                    "unexpected result for {domain:?} with {style:?}",
                );
            }
        }
    }

    #[test]
    fn primitive_projection_worklist_propagates_long_chains_in_either_source_order() {
        const LENGTH: usize = 4096;
        for reversed in [false, true] {
            let mut ir = projection_chain(LENGTH, false);
            if reversed {
                ir.schemas.reverse();
            }
            let projector = PrimitiveDomainProjector::new(&ir);

            assert_eq!(projector.domains.len(), LENGTH);
            assert!(
                projector
                    .domains
                    .iter()
                    .all(|projection| *projection == Projection::Known(Domain::STRING))
            );
        }
    }

    #[test]
    fn primitive_projection_worklist_propagates_unsupported_targets() {
        const LENGTH: usize = 4096;
        let ir = projection_chain(LENGTH, true);
        let projector = PrimitiveDomainProjector::new(&ir);

        assert!(
            projector
                .domains
                .iter()
                .all(|projection| *projection == Projection::Unsupported)
        );
    }

    #[test]
    fn primitive_projection_worklist_propagates_constraints_through_cycles() {
        let reference = |name: &str, pointer: &str| SchemaNode::Ref {
            target: SchemaRef {
                source_id: "openapi.json".to_owned(),
                json_pointer: format!("/components/schemas/{name}"),
            },
            meta: test_meta(pointer),
        };
        let ir = Ir {
            schemas: vec![
                NamedSchema {
                    name: "A".to_owned(),
                    schema: SchemaNode::AllOf {
                        branches: vec![
                            reference("B", "/components/schemas/A/allOf/0"),
                            test_primitive(PrimitiveType::String, "/components/schemas/A/allOf/1"),
                        ],
                        meta: test_meta("/components/schemas/A"),
                    },
                    source: SourceRef::new("openapi.json", "/components/schemas/A"),
                },
                NamedSchema {
                    name: "B".to_owned(),
                    schema: reference("A", "/components/schemas/B"),
                    source: SourceRef::new("openapi.json", "/components/schemas/B"),
                },
            ],
            ..Ir::default()
        };
        let projector = PrimitiveDomainProjector::new(&ir);

        assert!(
            projector
                .domains
                .iter()
                .all(|projection| *projection == Projection::Known(Domain::STRING))
        );
    }

    #[test]
    fn primitive_projection_worklist_tracks_composition_nullable_and_unknown_dependencies() {
        let reference = |name: &str, pointer: &str, nullable: bool| {
            let mut meta = test_meta(pointer);
            meta.nullable = nullable;
            SchemaNode::Ref {
                target: SchemaRef {
                    source_id: "openapi.json".to_owned(),
                    json_pointer: format!("/components/schemas/{name}"),
                },
                meta,
            }
        };
        let named = |name: &str, schema| NamedSchema {
            name: name.to_owned(),
            schema,
            source: SourceRef::new("openapi.json", format!("/components/schemas/{name}")),
        };
        let ir = Ir {
            schemas: vec![
                named(
                    "Any",
                    SchemaNode::AnyOf {
                        branches: vec![
                            reference("String", "/components/schemas/Any/anyOf/0", false),
                            test_primitive(
                                PrimitiveType::Number,
                                "/components/schemas/Any/anyOf/1",
                            ),
                        ],
                        discriminator: None,
                        meta: test_meta("/components/schemas/Any"),
                    },
                ),
                named(
                    "One",
                    SchemaNode::OneOf {
                        branches: vec![
                            reference("String", "/components/schemas/One/oneOf/0", false),
                            test_primitive(
                                PrimitiveType::Boolean,
                                "/components/schemas/One/oneOf/1",
                            ),
                        ],
                        discriminator: None,
                        meta: test_meta("/components/schemas/One"),
                    },
                ),
                named(
                    "Nullable",
                    reference("String", "/components/schemas/Nullable", true),
                ),
                named(
                    "UnknownRef",
                    reference("Unknown", "/components/schemas/UnknownRef", false),
                ),
                named(
                    "String",
                    test_primitive(PrimitiveType::String, "/components/schemas/String"),
                ),
                named(
                    "Unknown",
                    SchemaNode::Unknown {
                        reason: "test".to_owned(),
                        meta: test_meta("/components/schemas/Unknown"),
                    },
                ),
            ],
            ..Ir::default()
        };
        let projector = PrimitiveDomainProjector::new(&ir);

        assert_eq!(
            projector.domains,
            [
                Projection::Known(Domain::STRING.union(Domain::NUMBER)),
                Projection::Known(Domain::STRING.union(Domain::BOOLEAN)),
                Projection::Known(Domain::STRING.union(Domain::NULL)),
                Projection::Unsupported,
                Projection::Known(Domain::STRING),
                Projection::Unsupported,
            ]
        );
    }

    #[test]
    fn primitive_projection_resolves_two_schema_cycle_as_greatest_fixed_point() {
        let document = json!({
            "openapi": "3.1.0",
            "components": {
                "schemas": {
                    "A": { "$ref": "#/components/schemas/B" },
                    "B": {
                        "allOf": [
                            { "$ref": "#/components/schemas/A" },
                            { "type": "string" }
                        ]
                    }
                }
            },
            "paths": {
                "/cycle": {
                    "get": {
                        "responses": {
                            "200": {
                                "description": "cycle",
                                "content": {
                                    "text/plain": { "schema": { "$ref": "#/components/schemas/A" } }
                                }
                            }
                        }
                    }
                }
            }
        });
        let (_temp, analyzed, _config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let response_schema = &analyzed.ir.operations[0].responses[0].media_types[0].schema;
        assert!(matches!(response_schema, SchemaNode::Ref { .. }));
        let projector = PrimitiveDomainProjector::new(&analyzed.ir);

        assert_eq!(
            projector.project(response_schema),
            Projection::Known(Domain::STRING)
        );
    }

    #[test]
    fn informational_responses_produce_no_client_diagnostics() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/status": {
                    "get": {
                        "responses": {
                            "100": { "description": "continue" },
                            "1XX": { "description": "informational" },
                            "200": { "description": "accepted sibling" }
                        }
                    }
                }
            }
        });
        let diagnostics = client_diagnostics(&document);

        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    }

    #[test]
    fn response_classifier_matches_every_frozen_classifier_class() {
        let ir = Ir::default();
        let projector = PrimitiveDomainProjector::new(&ir);
        for (media, marked, expected) in [
            (
                "text/event-stream",
                false,
                DecoderClass::Streaming(crate::response_media::StreamKind::Sse),
            ),
            (
                "text/event-stream",
                true,
                DecoderClass::Streaming(crate::response_media::StreamKind::Sse),
            ),
            (
                "application/stream+json",
                true,
                DecoderClass::Streaming(crate::response_media::StreamKind::Raw),
            ),
            // The mark makes an eligible media type an opaque byte stream, whatever the buffered
            // classifier would have made of it.
            (
                "text/plain",
                true,
                DecoderClass::Streaming(crate::response_media::StreamKind::Raw),
            ),
            (
                "application/octet-stream",
                true,
                DecoderClass::Streaming(crate::response_media::StreamKind::Raw),
            ),
            (
                "application/json",
                true,
                DecoderClass::Streaming(crate::response_media::StreamKind::Raw),
            ),
            // A media class the buffered classifier refuses keeps its own refusal: the mark is not
            // a way to launder an undecodable entry into a byte stream that generates cleanly.
            ("multipart/mixed", true, DecoderClass::MultipartUnnamed),
            ("application/json", false, DecoderClass::Json),
            // Unregistered, so it decodes as the `text/*` it says it is rather than as the JSON it
            // probably means.
            ("text/json", false, DecoderClass::Text),
            ("application/vnd.api+json", false, DecoderClass::Json),
            ("application/xml", false, DecoderClass::Binary),
            ("text/xml", false, DecoderClass::Binary),
            ("application/atom+xml", false, DecoderClass::Binary),
            ("multipart/form-data", false, DecoderClass::Multipart),
            ("multipart/mixed", false, DecoderClass::MultipartUnnamed),
            ("multipart/*", false, DecoderClass::MultipartUnnamed),
            (
                "application/x-www-form-urlencoded",
                false,
                DecoderClass::Text,
            ),
            ("text/plain", false, DecoderClass::Text),
            ("text/html", false, DecoderClass::Text),
            ("application/octet-stream", false, DecoderClass::Binary),
            ("image/png", false, DecoderClass::Binary),
            ("application/pdf", false, DecoderClass::Binary),
        ] {
            assert_eq!(
                classify_response_media(&classifier_media(media, marked), &projector),
                expected,
                "{media}"
            );
        }

        let mut unsupported_xml = classifier_media("text/xml", false);
        unsupported_xml.schema_present = true;
        unsupported_xml.schema = SchemaNode::Unknown {
            reason: "test".to_owned(),
            meta: test_meta("/unsupported-xml"),
        };
        assert_eq!(
            classify_response_media(&unsupported_xml, &projector),
            DecoderClass::Binary
        );

        // Structural XML is refused, and the mark does not change that.
        let mut structural_xml = classifier_media("application/xml", true);
        structural_xml.schema_present = true;
        structural_xml.schema = SchemaNode::Object {
            properties: Vec::new(),
            additional_properties: AdditionalProperties::Allowed(None),
            dependent_required: Vec::new(),
            finite: None,
            extra_required: Vec::new(),
            meta: test_meta("/structural-xml"),
        };
        assert_eq!(
            classify_response_media(&structural_xml, &projector),
            DecoderClass::Xml
        );
    }

    #[test]
    fn a_streaming_request_body_is_carried_as_a_stream_with_no_diagnostic() {
        let document = json!({
            "openapi": "3.1.0",
            "servers": [{ "url": "https://stream.example.test" }],
            "paths": {
                "/publish": {
                    "post": {
                        "operationId": "publish",
                        "requestBody": {
                            "required": true,
                            "content": {
                                "text/event-stream": { "schema": { "type": "object" } }
                            }
                        },
                        "responses": { "204": { "description": "accepted" } }
                    }
                },
                "/upload": {
                    "post": {
                        "operationId": "upload",
                        "requestBody": {
                            "required": true,
                            "content": {
                                "application/octet-stream": { "x-oasts-streaming": true }
                            }
                        },
                        "responses": { "204": { "description": "accepted" } }
                    }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({
                "authEnforcement": "types",
                "baseUrl": { "source": "server", "index": 0 }
            }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);

        assert!(sink.into_sorted_vec().is_empty());
        for operation in &model.operations {
            assert!(
                matches!(operation.body_plan, Some(BodyPlan::TopLevelStream { .. })),
                "{:?}",
                operation.body_plan
            );
        }
    }

    #[test]
    fn a_raw_stream_is_unchecked_data_whatever_the_validation_setting() {
        let document = json!({
            "openapi": "3.1.0",
            "servers": [{ "url": "https://stream.example.test" }],
            "paths": {
                "/blob": {
                    "get": {
                        "operationId": "downloadBlob",
                        "responses": {
                            "200": {
                                "description": "raw bytes",
                                "content": {
                                    "application/octet-stream": { "x-oasts-streaming": true }
                                }
                            },
                            "503": {
                                "description": "an error branch streams too, and is not data",
                                "content": {
                                    "application/octet-stream": { "x-oasts-streaming": true }
                                }
                            }
                        }
                    }
                },
                "/events": {
                    "get": {
                        "operationId": "watchEvents",
                        "responses": {
                            "200": {
                                "description": "checked per event, so never unchecked data",
                                "content": {
                                    "text/event-stream": { "schema": { "type": "object" } }
                                }
                            }
                        }
                    }
                }
            }
        });
        // Response validation is ON in every case: this half of the policy is the one the config
        // layer cannot answer, so being on must not silence it.
        // The SSE branch contributes nothing here: its events are validated one at a time when
        // response validation is on, so it is not unchecked data under any policy.
        for (policy, expected) in [
            ("error", vec!["OASTS5205"]),
            ("warn", vec!["OASTS5206"]),
            ("allow", Vec::new()),
        ] {
            let (_temp, analyzed, config) = analyzed_with_validation(
                &document,
                json!({
                    "authEnforcement": "types",
                    "baseUrl": { "source": "server", "index": 0 }
                }),
                json!({
                    "engine": "generated",
                    "request": true,
                    "response": true,
                    "unchecked": policy
                }),
            );
            let mut sink = DiagnosticSink::new();
            let _ = build_client_model(&analyzed, &config, &mut sink);
            let codes = sink
                .into_sorted_vec()
                .into_iter()
                .map(|diagnostic| diagnostic.code)
                .collect::<Vec<_>>();
            assert_eq!(codes, expected, "unchecked: {policy}");
        }
    }

    #[test]
    fn a_range_or_default_key_can_be_selected_on_a_2xx_so_its_raw_stream_is_unchecked_data() {
        // The policy only speaks about data the caller receives on success. A `2XX` key and a
        // `default` key can both be the branch a 2xx response selects, so a raw stream under either
        // is unchecked success data; a `4XX` key never can, so its stream is an error payload the
        // policy has nothing to say about.
        let document = json!({
            "openapi": "3.1.0",
            "servers": [{ "url": "https://stream.example.test" }],
            "paths": {
                "/ranged": {
                    "get": {
                        "operationId": "watchRanged",
                        "responses": {
                            "2XX": {
                                "description": "any success streams",
                                "content": {
                                    "application/octet-stream": { "x-oasts-streaming": true }
                                }
                            },
                            "4XX": {
                                "description": "a client error streams too, and is not data",
                                "content": {
                                    "application/octet-stream": { "x-oasts-streaming": true }
                                }
                            },
                            "default": {
                                "description": "anything else streams too",
                                "content": {
                                    "application/octet-stream": { "x-oasts-streaming": true }
                                }
                            }
                        }
                    }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed_with_validation(
            &document,
            json!({
                "authEnforcement": "types",
                "baseUrl": { "source": "server", "index": 0 }
            }),
            json!({
                "engine": "generated",
                "request": true,
                "response": true,
                "unchecked": "warn"
            }),
        );
        let mut sink = DiagnosticSink::new();
        let _ = build_client_model(&analyzed, &config, &mut sink);
        let reported = sink
            .into_sorted_vec()
            .into_iter()
            .map(|diagnostic| (diagnostic.code, diagnostic.message))
            .collect::<Vec<_>>();

        assert_eq!(
            reported
                .iter()
                .map(|(code, _)| *code)
                .collect::<Vec<&str>>(),
            ["OASTS5206", "OASTS5206"],
            "{reported:?}"
        );
        assert!(
            reported
                .iter()
                .any(|(_, message)| message.contains("response key '2XX'")),
            "{reported:?}"
        );
        assert!(
            reported
                .iter()
                .any(|(_, message)| message.contains("response key 'default'")),
            "{reported:?}"
        );
    }

    #[test]
    fn a_streaming_mark_reaches_every_media_class_the_classifier_does_not_refuse() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/stream": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "text/event-stream": { "schema": { "type": "string" } },
                                "application/json": { "schema": { "type": "object" } }
                            }
                        },
                        "responses": {
                            "200": {
                                "description": "marked json",
                                "content": {
                                    "application/stream+json": {
                                        "x-oasts-streaming": true,
                                        "schema": { "type": "object" }
                                    }
                                }
                            },
                            "201": {
                                "description": "marked xml",
                                "content": {
                                    "application/stream+xml": {
                                        "x-oasts-streaming": true,
                                        "schema": { "type": "string" }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        });
        let diagnostics = client_diagnostics(&document);

        // Nothing is refused: the marked `+json` response streams, and the marked `+xml` one has a
        // schema needing no structural mapping, so it is opaque bytes the mark can legitimately
        // claim rather than a class the XML rule owns.
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
    }

    #[test]
    fn text_xml_requests_are_text_while_xml_responses_stay_binary() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/opaque": {
                    "post": {
                        "operationId": "opaqueXml",
                        "requestBody": {
                            "content": {
                                "application/xml": {},
                                "text/xml": {},
                                "image/svg+xml": {}
                            }
                        },
                        "responses": {
                            "200": {
                                "description": "opaque",
                                "content": {
                                    "application/xml": {},
                                    "text/xml": {},
                                    "image/svg+xml": {}
                                }
                            }
                        }
                    }
                },
                "/string": {
                    "post": {
                        "operationId": "stringXml",
                        "requestBody": {
                            "content": {
                                "text/xml": { "schema": { "type": ["string", "null"] } }
                            }
                        },
                        "responses": {
                            "200": {
                                "description": "opaque string",
                                "content": {
                                    "text/xml": { "schema": { "type": "string", "format": "binary" } }
                                }
                            }
                        }
                    }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);

        assert!(sink.as_slice().is_empty());
        let opaque = model
            .operations
            .iter()
            .find(|plan| {
                analyzed
                    .ir
                    .operations
                    .get(plan.operation_index)
                    .and_then(|operation| operation.operation_id.as_deref())
                    == Some("opaqueXml")
            })
            .expect("opaque operation");
        let (arms, _) = opaque
            .body_plan
            .as_ref()
            .and_then(BodyPlan::discriminated_arms)
            .expect("discriminated opaque body");
        assert!(arms.iter().any(|arm| {
            arm.media == "text/xml" && matches!(arm.plan, BodyPlan::TopLevelText { .. })
        }));
        assert!(arms.iter().all(|arm| {
            arm.media == "text/xml" || matches!(arm.plan, BodyPlan::TopLevelBinary { .. })
        }));
        assert!(
            opaque.response_table[0]
                .media
                .iter()
                .all(|media| media.decoder == DecoderClass::Binary)
        );

        let string = model
            .operations
            .iter()
            .find(|plan| {
                analyzed
                    .ir
                    .operations
                    .get(plan.operation_index)
                    .and_then(|operation| operation.operation_id.as_deref())
                    == Some("stringXml")
            })
            .expect("string operation");
        let expected_text_variant = BodyPlan::TopLevelText {
            media: String::new(),
            schema: None,
            source: test_meta("/expected-binary").source,
        };
        assert_eq!(
            std::mem::discriminant(string.body_plan.as_ref().expect("string request body")),
            std::mem::discriminant(&expected_text_variant)
        );
        assert_eq!(
            string.response_table[0].media[0].decoder,
            DecoderClass::Binary
        );
    }

    #[test]
    fn oasts1403_rejects_structural_xml_requests_and_responses() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/xml": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "text/xml": { "schema": { "type": "object" } },
                                "application/json": { "schema": { "type": "object" } }
                            }
                        },
                        "responses": {
                            "200": {
                                "description": "xml",
                                "content": {
                                    "application/atom+xml": { "schema": { "type": "object" } }
                                }
                            },
                            "201": {
                                "description": "json sibling",
                                "content": {
                                    "application/json": { "schema": { "type": "object" } }
                                }
                            },
                            "202": {
                                "description": "text xml",
                                "content": {
                                    "text/xml": { "schema": { "type": "object" } }
                                }
                            },
                            "203": {
                                "description": "mixed xml",
                                "content": {
                                    "text/xml": { "schema": { "anyOf": [{ "type": "string" }, { "type": "object" }] } }
                                }
                            }
                        }
                    }
                }
            }
        });
        let diagnostics = client_diagnostics(&document);

        assert_eq!(
            diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.code == "OASTS5201")
                .count(),
            4
        );
    }

    #[test]
    fn oasts1404_rejects_only_multipart_responses() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/multipart": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "multipart/form-data": { "schema": { "type": "object" } }
                            }
                        },
                        "responses": {
                            "200": {
                                "description": "unsupported response",
                                "content": {
                                    "multipart/mixed": { "schema": { "type": "object" } }
                                }
                            },
                            "201": {
                                "description": "binary sibling",
                                "content": {
                                    "application/octet-stream": { "schema": { "type": "string" } }
                                }
                            },
                            "202": {
                                "description": "decodable form-data sibling",
                                "content": {
                                    "multipart/form-data": { "schema": { "type": "object" } }
                                }
                            }
                        }
                    }
                }
            }
        });
        let diagnostics = client_diagnostics(&document);

        // Only the subtype with no part-naming convention is rejected: `multipart/form-data` names
        // its parts, so it decodes, and the multipart *request* body was never in question.
        let rejected = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == "OASTS5202")
            .collect::<Vec<_>>();
        assert_eq!(rejected.len(), 1);
        assert!(rejected[0].message.contains("multipart/mixed"));
    }

    /// `text/json` is text in both directions. It used to be text on the way out and JSON on the
    /// way back, which made one media type in one document mean two things; unregistering it here
    /// is what closed that. A document that carries JSON says `application/json`.
    #[test]
    fn text_json_is_text_in_both_directions() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/json": {
                    "post": {
                        "operationId": "textJson",
                        "requestBody": {
                            "content": {
                                "text/json": {
                                    "schema": { "type": "string" }
                                }
                            }
                        },
                        "responses": {
                            "202": {
                                "description": "accepted",
                                "content": {
                                    "text/json": { "schema": { "type": "string" } }
                                }
                            }
                        }
                    }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);

        assert!(sink.as_slice().is_empty());
        let operation = &model.operations[0];
        assert!(matches!(
            operation.body_plan,
            Some(BodyPlan::TopLevelText { ref media, .. }) if media == "text/json"
        ));
        assert_eq!(operation.accept.as_deref(), Some("text/json"));
        assert_eq!(operation.response_table[0].media[0].media, "text/json");
        assert_eq!(
            operation.response_table[0].media[0].decoder,
            DecoderClass::Text
        );
    }

    #[test]
    fn oasts1405_requires_string_projection_for_text_branches() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/projection": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "text/plain": { "schema": { "type": "object" } },
                                "application/json": { "schema": { "type": "object" } }
                            }
                        },
                        "responses": {
                            "200": { "description": "absent schema", "content": { "text/plain": {} } },
                            "201": { "description": "string", "content": { "text/plain": { "schema": { "type": "string" } } } },
                            "202": { "description": "true", "content": { "text/plain": { "schema": true } } },
                            "203": { "description": "false", "content": { "text/plain": { "schema": false } } },
                            "206": { "description": "typeless", "content": { "text/plain": { "schema": {} } } },
                            "207": { "description": "number const", "content": { "text/plain": { "schema": { "const": 1 } } } },
                            "208": { "description": "string enum", "content": { "application/x-www-form-urlencoded": { "schema": { "enum": ["ok"] } } } },
                            "209": { "description": "anyOf", "content": { "text/plain": { "schema": { "anyOf": [{ "type": "integer" }, { "type": "string" }] } } } },
                            "210": { "description": "oneOf", "content": { "text/plain": { "schema": { "oneOf": [{ "type": "boolean" }, { "type": "string" }] } } } },
                            "211": { "description": "allOf", "content": { "text/plain": { "schema": { "allOf": [{ "type": "string" }, { "type": "integer" }] } } } },
                            "212": { "description": "object", "content": { "text/plain": { "schema": { "type": "object" } } } }
                        }
                    }
                }
            }
        });
        let diagnostics = client_diagnostics(&document);

        assert_eq!(
            diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.code == "OASTS5203")
                .count(),
            5
        );
    }

    #[test]
    fn oasts1405_defers_to_existing_unsupported_keyword_diagnostic() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/unsupported": {
                    "get": {
                        "responses": {
                            "200": {
                                "description": "unsupported schema",
                                "content": {
                                    "text/plain": { "schema": { "if": { "type": "integer" } } }
                                }
                            }
                        }
                    }
                }
            }
        });
        let (_temp, analyzed, config, mut sink) = analyzed_with_diagnostics(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let _ = build_client_model(&analyzed, &config, &mut sink);
        let diagnostics = sink.into_sorted_vec();

        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == "OASTS2201")
        );
        assert!(
            !diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == "OASTS5203")
        );
    }

    #[test]
    fn oasts1406_warns_and_suppresses_classification_for_static_bodyless_media() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/head": {
                    "head": {
                        "responses": {
                            "200": {
                                "description": "head body",
                                "content": {
                                    "text/event-stream": { "schema": { "type": "string" } }
                                }
                            }
                        }
                    }
                },
                "/statuses": {
                    "get": {
                        "responses": {
                            "204": { "description": "xml", "content": { "application/xml": { "schema": { "type": "string" } } } },
                            "205": { "description": "multipart", "content": { "multipart/mixed": { "schema": { "type": "object" } } } },
                            "304": { "description": "marked", "content": { "application/custom": { "x-oasts-streaming": true, "schema": { "type": "string" } } } },
                            "2XX": { "description": "dynamic sibling", "content": { "application/json": { "schema": { "type": "object" } } } }
                        }
                    }
                }
            }
        });
        let diagnostics = client_diagnostics(&document);
        let bodyless = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == "OASTS5204")
            .collect::<Vec<_>>();

        assert_eq!(bodyless.len(), 4);
        assert!(
            bodyless
                .iter()
                .all(|diagnostic| diagnostic.severity == Severity::Warning)
        );
        assert!(
            !diagnostics
                .iter()
                .any(|diagnostic| { matches!(diagnostic.code, "OASTS5201" | "OASTS5202") })
        );
    }

    #[test]
    fn cookie_parameters_plan_as_form_without_diagnostics() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/cookie": {
                    "get": {
                        "operationId": "cookieOp",
                        "parameters": [
                            { "name": "session", "in": "cookie", "schema": { "type": "string" } },
                            { "name": "safe", "in": "query", "schema": { "type": "string" } }
                        ],
                        "responses": { "200": { "description": "ok" } }
                    }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);
        assert!(sink.as_slice().is_empty(), "{:#?}", sink.as_slice());

        let cookie = model.operations[0]
            .param_plans
            .iter()
            .find(|plan| plan.name == "session")
            .expect("cookie param plan");
        assert_eq!(
            cookie.resolved,
            ResolvedParameterSerialization {
                location: ParamLocation::Cookie,
                style: ParamStyle::Form,
                explode: true,
                allow_reserved: false,
                // A cookie parameter reuses the query-form serializer; location drives Cookie framing.
                helper: HelperId::QueryForm,
            }
        );
    }

    #[test]
    fn allow_reserved_is_forced_off_on_non_query_locations() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/cookie": {
                    "get": {
                        "operationId": "cookieOp",
                        "parameters": [
                            {
                                "name": "session",
                                "in": "cookie",
                                "allowReserved": true,
                                "schema": { "type": "string" }
                            },
                            {
                                "name": "reserved",
                                "in": "query",
                                "allowReserved": true,
                                "schema": { "type": "string" }
                            }
                        ],
                        "responses": { "200": { "description": "ok" } }
                    }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);

        let plans = &model.operations[0].param_plans;
        let cookie = plans
            .iter()
            .find(|plan| plan.name == "session")
            .expect("cookie param plan");
        assert!(
            !cookie.resolved.allow_reserved,
            "allowReserved must be forced off for a cookie parameter"
        );
        // The query parameter keeps allowReserved, proving the guard is scoped to non-query.
        let query = plans
            .iter()
            .find(|plan| plan.name == "reserved")
            .expect("query param plan");
        assert!(
            query.resolved.allow_reserved,
            "allowReserved stays honored for a query parameter"
        );
    }

    /// The client model and diagnostics for one operation whose parameters are `parameters`.
    fn parameter_model(version: &str, parameters: Value) -> (ClientModel, DiagnosticSink) {
        let document = json!({
            "openapi": version,
            "paths": {
                "/items/{id}": {
                    "get": {
                        "operationId": "getItem",
                        "parameters": parameters,
                        "responses": { "200": { "description": "ok" } }
                    }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);
        (model, sink)
    }

    #[test]
    fn allow_reserved_reaches_path_and_form_cookie_parameters_from_3_2() {
        let parameters = json!([
            { "name": "id", "in": "path", "required": true, "allowReserved": true, "schema": { "type": "string" } },
            { "name": "session", "in": "cookie", "allowReserved": true, "schema": { "type": "string" } },
            { "name": "x-trace", "in": "header", "allowReserved": true, "schema": { "type": "string" } }
        ]);
        let resolved = |version: &str| {
            let (model, sink) = parameter_model(version, parameters.clone());
            assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
            model.operations[0]
                .param_plans
                .iter()
                .map(|plan| (plan.resolved.allow_reserved, plan.resolved.helper))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            resolved("3.2.0"),
            [
                (true, HelperId::PathSimple),
                (true, HelperId::CookieForm),
                (false, HelperId::HeaderSimple),
            ]
        );
        assert_eq!(
            resolved("3.1.1"),
            [
                (false, HelperId::PathSimple),
                (false, HelperId::QueryForm),
                (false, HelperId::HeaderSimple),
            ]
        );
    }

    #[test]
    fn a_3_2_cookie_collection_ignores_allow_reserved_with_a_warning() {
        let parameters = json!([
            { "name": "id", "in": "path", "required": true, "schema": { "type": "string" } },
            { "name": "tags", "in": "cookie", "allowReserved": true, "schema": { "type": "array", "items": { "type": "string" } } },
            { "name": "prefs", "in": "cookie", "allowReserved": true, "schema": { "type": "object", "additionalProperties": { "type": "string" } } },
            { "name": "session", "in": "cookie", "allowReserved": true, "schema": { "type": "string" } },
            { "name": "plain", "in": "cookie", "schema": { "type": "array", "items": { "type": "string" } } },
            { "name": "mixed", "in": "cookie", "allowReserved": true, "schema": { "type": ["string", "array"], "items": { "type": "string" } } }
        ]);
        let outcome = |version: &str| {
            let (model, sink) = parameter_model(version, parameters.clone());
            let plans = model.operations[0]
                .param_plans
                .iter()
                .map(|plan| {
                    (
                        plan.name.as_str().to_owned(),
                        plan.resolved.allow_reserved,
                        plan.resolved.helper,
                    )
                })
                .collect::<Vec<_>>();
            let diagnostics = sink
                .as_slice()
                .iter()
                .map(|diagnostic| {
                    (
                        diagnostic.code,
                        diagnostic.severity,
                        diagnostic.message.clone(),
                    )
                })
                .collect::<Vec<_>>();
            (plans, diagnostics)
        };
        let (plans, diagnostics) = outcome("3.2.0");
        assert_eq!(
            plans,
            [
                ("id".to_owned(), false, HelperId::PathSimple),
                ("tags".to_owned(), false, HelperId::QueryForm),
                ("prefs".to_owned(), false, HelperId::QueryForm),
                ("session".to_owned(), true, HelperId::CookieForm),
                ("plain".to_owned(), false, HelperId::QueryForm),
                ("mixed".to_owned(), false, HelperId::QueryForm),
            ]
        );
        assert_eq!(
            diagnostics,
            [
                (
                    "OASTS5008",
                    Severity::Warning,
                    "cookie parameter 'tags' ignores allowReserved: true because its schema admits or may admit an array or an object, and the Cookie header cannot carry the ',' that separates the members; it is serialized as without allowReserved".to_owned()
                ),
                (
                    "OASTS5008",
                    Severity::Warning,
                    "cookie parameter 'prefs' ignores allowReserved: true because its schema admits or may admit an array or an object, and the Cookie header cannot carry the ',' that separates the members; it is serialized as without allowReserved".to_owned()
                ),
                (
                    "OASTS5008",
                    Severity::Warning,
                    "cookie parameter 'mixed' ignores allowReserved: true because its schema admits or may admit an array or an object, and the Cookie header cannot carry the ',' that separates the members; it is serialized as without allowReserved".to_owned()
                ),
            ]
        );
        // OpenAPI 3.1 never applied allowReserved to a cookie, so there is nothing to ignore.
        let (plans, diagnostics) = outcome("3.1.1");
        assert!(plans.iter().all(|(_, allow_reserved, _)| !allow_reserved));
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    }

    #[test]
    fn a_3_2_cookie_parameter_rejects_an_explicit_false_explode() {
        let cookie = |explode: Value| {
            let mut parameter =
                json!({ "name": "prefs", "in": "cookie", "schema": { "type": "string" } });
            if !explode.is_null() {
                parameter["explode"] = explode;
            }
            json!([
                { "name": "id", "in": "path", "required": true, "schema": { "type": "string" } },
                parameter
            ])
        };
        let codes = |version: &str, explode: Value| {
            let (_model, sink) = parameter_model(version, cookie(explode));
            sink.as_slice()
                .iter()
                .map(|diagnostic| (diagnostic.code, diagnostic.severity))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            codes("3.2.0", json!(false)),
            [("OASTS5007", Severity::Error)]
        );
        assert!(codes("3.2.0", json!(true)).is_empty());
        assert!(codes("3.2.0", Value::Null).is_empty());
        assert!(codes("3.1.1", json!(false)).is_empty());
    }

    #[test]
    fn deep_object_false_explode_wording_follows_the_version() {
        let parameters = json!([
            { "name": "id", "in": "path", "required": true, "schema": { "type": "string" } },
            {
                "name": "filter",
                "in": "query",
                "style": "deepObject",
                "explode": false,
                "schema": { "type": "object", "properties": { "a": { "type": "string" } } }
            }
        ]);
        let message = |version: &str| {
            let (_model, sink) = parameter_model(version, parameters.clone());
            let messages = sink
                .as_slice()
                .iter()
                .filter(|diagnostic| diagnostic.code == CODE_DEEP_OBJECT_FALSE_EXPLODE)
                .map(|diagnostic| diagnostic.message.clone())
                .collect::<Vec<_>>();
            assert_eq!(messages.len(), 1, "{version}: {:#?}", sink.as_slice());
            messages[0].clone()
        };
        assert_eq!(
            message("3.2.0"),
            "explode: false has no effect with deepObject; treating as deepObject"
        );
        assert_eq!(
            message("3.1.1"),
            "explode: false with deepObject is undefined in OAS; treating as deepObject"
        );
    }

    fn content_param_model(
        location: &str,
        media: &str,
        schema: Value,
    ) -> (ClientModel, Vec<Diagnostic>) {
        let required = location == "path";
        let path = if location == "path" {
            "/items/{p}"
        } else {
            "/items"
        };
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                path: {
                    "get": {
                        "operationId": "contentOp",
                        "parameters": [
                            {
                                "name": "p",
                                "in": location,
                                "required": required,
                                "content": { media: { "schema": schema } }
                            }
                        ],
                        "responses": { "200": { "description": "ok" } }
                    }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);
        (model, sink.into_sorted_vec())
    }

    fn only_param(model: &ClientModel) -> &ParameterPlan {
        &model.operations[0].param_plans[0]
    }

    #[test]
    fn json_content_parameter_stays_typed_and_selects_the_content_json_helper() {
        let (model, diagnostics) = content_param_model(
            "query",
            "application/json",
            json!({ "type": "object", "properties": { "n": { "type": "integer" } } }),
        );
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let plan = only_param(&model);
        assert_eq!(plan.resolved.helper, HelperId::ContentJsonQuery);
        assert!(plan.resolved.helper.is_content_json());
        // The input stays typed from the content schema, so the object schema is preserved verbatim.
        assert!(!plan.caller_serialized);
        assert!(matches!(&plan.schema, SchemaNode::Object { .. }));
    }

    #[test]
    fn text_plain_string_content_parameter_is_a_typed_passthrough() {
        let (model, diagnostics) =
            content_param_model("query", "text/plain", json!({ "type": "string" }));
        // A string-shaped text/plain content parameter serializes exactly like a schema+style string
        // — the location default helper, a typed input, and no OASTS5006.
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let plan = only_param(&model);
        assert_eq!(plan.resolved.helper, HelperId::QueryFormExplode);
        assert!(!plan.caller_serialized);
    }

    #[test]
    fn unserializable_content_parameter_is_caller_serialized_with_one_warning() {
        let (model, diagnostics) =
            content_param_model("query", "application/xml", json!({ "type": "object" }));
        let plan = only_param(&model);
        // The client cannot serialize XML, so the caller supplies the pre-serialized string and the
        // location default helper forwards it.
        assert!(plan.caller_serialized);
        assert_eq!(plan.resolved.helper, HelperId::QueryForm);
        let warnings: Vec<_> = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == "OASTS5006")
            .collect();
        assert_eq!(warnings.len(), 1, "{diagnostics:#?}");
        assert_eq!(warnings[0].severity, Severity::Warning);
        assert!(warnings[0].message.contains("application/xml"));
        assert!(warnings[0].message.contains("caller-serialized"));
    }

    #[test]
    fn text_plain_non_string_content_parameter_is_caller_serialized() {
        // The passthrough is string-only; text/plain over a non-string schema falls to OASTS5006.
        let (model, diagnostics) =
            content_param_model("query", "text/plain", json!({ "type": "object" }));
        assert!(only_param(&model).caller_serialized);
        assert_eq!(
            diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.code == "OASTS5006")
                .count(),
            1,
        );
    }

    #[test]
    fn json_content_helper_is_selected_per_location() {
        for (location, expected) in [
            ("path", HelperId::ContentJsonPath),
            ("query", HelperId::ContentJsonQuery),
            ("header", HelperId::ContentJsonHeader),
            // A cookie JSON parameter reuses the query serializer.
            ("cookie", HelperId::ContentJsonQuery),
        ] {
            let (model, diagnostics) =
                content_param_model(location, "application/json", json!({ "type": "object" }));
            assert!(diagnostics.is_empty(), "{location}: {diagnostics:#?}");
            assert_eq!(only_param(&model).resolved.helper, expected, "{location}");
        }
    }

    #[test]
    fn caller_serialized_content_uses_the_location_default_helper() {
        for (location, expected) in [
            ("path", HelperId::PathSimple),
            ("query", HelperId::QueryForm),
            ("header", HelperId::HeaderSimple),
            // A cookie parameter reuses the query-form serializer.
            ("cookie", HelperId::QueryForm),
        ] {
            let (model, diagnostics) =
                content_param_model(location, "application/xml", json!({ "type": "object" }));
            let plan = only_param(&model);
            assert!(plan.caller_serialized, "{location}");
            assert_eq!(plan.resolved.helper, expected, "{location}");
            assert_eq!(
                diagnostics
                    .iter()
                    .filter(|diagnostic| diagnostic.code == "OASTS5006")
                    .count(),
                1,
                "{location}"
            );
        }
    }

    #[test]
    fn oasts1411_drops_forbidden_parameters_and_rejects_active_header_api_keys() {
        let document = json!({
            "openapi": "3.1.0",
            "security": [{ "proxyKey": [] }],
            "components": {
                "securitySchemes": {
                    "proxyKey": { "type": "apiKey", "in": "header", "name": "Proxy-Secret" },
                    "inactive": { "type": "apiKey", "in": "header", "name": "Host" }
                }
            },
            "paths": {
                "/headers": {
                    "get": {
                        "parameters": [
                            { "name": "Content-Length", "in": "header", "schema": { "type": "string" } },
                            { "name": "X-HTTP-Method", "in": "header", "schema": { "type": "string" } },
                            { "name": "X-Safe", "in": "header", "schema": { "type": "string" } }
                        ],
                        "responses": { "200": { "description": "ok" } }
                    }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);
        let diagnostics = sink.as_slice();

        assert_eq!(
            diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.code == "OASTS5001")
                .count(),
            2
        );
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.code == "OASTS5001"
                && diagnostic.severity == Severity::Warning
                && diagnostic.message.contains("Content-Length")
        }));
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.code == "OASTS5001"
                && diagnostic.severity == Severity::Error
                && diagnostic.message.contains("proxyKey")
        }));
        assert!(!diagnostics.iter().any(|diagnostic| {
            diagnostic.code == "OASTS5001"
                && (diagnostic.message.contains("X-HTTP-Method")
                    || diagnostic.message.contains("inactive"))
        }));
        assert_eq!(
            model.operations[0]
                .param_plans
                .iter()
                .map(|parameter| parameter.name.as_str())
                .collect::<Vec<_>>(),
            ["X-HTTP-Method", "X-Safe"]
        );
    }

    #[test]
    fn fetch_header_filter_does_not_apply_to_webhooks_or_callbacks() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/subscribe": {
                    "post": {
                        "operationId": "subscribe",
                        "callbacks": {
                            "delivery": {
                                "{$request.body#/url}": {
                                    "post": {
                                        "operationId": "deliver",
                                        "parameters": [
                                            { "name": "Cookie", "in": "header", "required": true, "schema": { "type": "string" } }
                                        ],
                                        "responses": { "204": { "description": "ok" } }
                                    }
                                }
                            }
                        },
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            },
            "webhooks": {
                "ping": {
                    "post": {
                        "operationId": "ping",
                        "parameters": [
                            { "name": "Host", "in": "header", "required": true, "schema": { "type": "string" } }
                        ],
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        assert_eq!(
            analyzed.ir.webhooks[0].operations[0].parameters[0].name,
            "Host"
        );
        assert_eq!(
            analyzed.ir.operations[0].callbacks[0].expressions[0].operations[0].parameters[0].name,
            "Cookie"
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);
        assert_eq!(model.operations.len(), 1);
        assert!(sink.as_slice().is_empty(), "{:#?}", sink.as_slice());
    }

    #[test]
    fn oasts1412_rejects_active_api_key_owned_header_collisions() {
        let document = json!({
            "openapi": "3.1.0",
            "components": {
                "securitySchemes": {
                    "acceptKey": { "type": "apiKey", "in": "header", "name": "Accept" },
                    "contentKey": { "type": "apiKey", "in": "header", "name": "content-TYPE" },
                    "safeKey": { "type": "apiKey", "in": "header", "name": "X-Key" }
                }
            },
            "paths": {
                "/collision": {
                    "get": {
                        "security": [{ "acceptKey": [] }, { "contentKey": [] }, { "safeKey": [] }],
                        "responses": { "200": { "description": "ok" } }
                    }
                }
            }
        });
        let diagnostics = client_diagnostics(&document);

        assert_eq!(
            diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.code == "OASTS5002")
                .count(),
            2
        );
    }

    #[test]
    fn oasts1413_rejects_parameter_and_and_alternative_wire_key_collisions() {
        let document = json!({
            "openapi": "3.1.0",
            "components": {
                "securitySchemes": {
                    "queryKey": { "type": "apiKey", "in": "query", "name": "token" },
                    "headerA": { "type": "apiKey", "in": "header", "name": "X-Credential" },
                    "headerB": { "type": "apiKey", "in": "header", "name": "x-credential" },
                    "safe": { "type": "apiKey", "in": "query", "name": "other" }
                }
            },
            "paths": {
                "/security": {
                    "get": {
                        "parameters": [
                            { "name": "token", "in": "query", "schema": { "type": "string" } },
                            { "name": "X-Input", "in": "header", "schema": { "type": "string" } }
                        ],
                        "security": [
                            { "queryKey": [] },
                            { "headerA": [], "headerB": [] },
                            { "safe": [] }
                        ],
                        "responses": { "200": { "description": "ok" } }
                    }
                }
            }
        });
        let diagnostics = client_diagnostics(&document);

        assert_eq!(
            diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.code == "OASTS5003")
                .count(),
            2
        );
    }

    #[test]
    fn oasts1414_rejects_only_control_bytes_in_multipart_field_names() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/fields": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "multipart/form-data": {
                                    "schema": {
                                        "type": "object",
                                        "properties": {
                                            "safe\"slash\\é": { "type": "string" },
                                            "bad\nname": { "type": "string" },
                                            "bad\u{0001}name": { "type": "string" }
                                        }
                                    }
                                }
                            }
                        },
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });
        let diagnostics = client_diagnostics(&document);

        assert_eq!(
            diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.code == "OASTS5101")
                .count(),
            2
        );
    }

    #[test]
    fn multipart_ignores_forbidden_headers_and_passes_content_encoding_through() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/parts": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "multipart/form-data": {
                                    "schema": {
                                        "type": "object",
                                        "properties": {
                                            "custom": { "type": "string" },
                                            "encoded": { "type": "string", "contentEncoding": "base64" },
                                            "quoted": { "type": "string" },
                                            "binary": { "type": "string" }
                                        }
                                    },
                                    "encoding": {
                                        "custom": {
                                            "headers": {
                                                "X-Custom": { "schema": { "type": "string" } }
                                            }
                                        },
                                        "quoted": {
                                            "headers": {
                                                "Content-Transfer-Encoding": { "schema": { "const": "quoted-printable" } }
                                            }
                                        },
                                        "binary": {
                                            "headers": {
                                                "Content-Transfer-Encoding": { "schema": { "const": "BiNaRy" } }
                                            }
                                        }
                                    }
                                }
                            }
                        },
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);
        let diagnostics = sink.into_sorted_vec();
        let fields = model.operations[0]
            .body_plan
            .as_ref()
            .expect("body plan")
            .multipart_fields()
            .expect("multipart body");
        let field = |name: &str| {
            fields
                .iter()
                .find(|field| field.name == name)
                .expect("field")
        };

        assert_eq!(diagnostics.len(), 2);
        for code in ["OASTS5102", "OASTS5104"] {
            let diagnostic = diagnostics
                .iter()
                .find(|diagnostic| diagnostic.code == code)
                .expect("diagnostic");
            assert_eq!(diagnostic.severity, Severity::Warning);
        }
        assert_eq!(field_payloads(field("encoded")), [PayloadKind::Text]);
        for name in ["custom", "quoted", "binary"] {
            assert!(!field(name).wrapper.wrapped);
        }
    }

    #[test]
    fn oasts1415_warns_only_for_declared_unsupported_cte_values() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/cte": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "multipart/form-data": {
                                    "schema": {
                                        "type": "object",
                                        "properties": {
                                            "badEncoding": { "type": "string", "contentEncoding": "base64url" },
                                            "badHeader": { "type": "string" },
                                            "nonStringHeader": { "type": "string" },
                                            "nonStringConst": { "type": "string" },
                                            "badComposition": { "type": "string", "contentEncoding": "7bit" },
                                            "matching": { "type": "string", "contentEncoding": "binary" },
                                            "unconstrained": { "type": "string", "contentEncoding": "8bit" },
                                            "broadCaller": { "type": "string" }
                                        }
                                    },
                                    "encoding": {
                                        "badHeader": {
                                            "headers": {
                                                "Content-Transfer-Encoding": { "schema": { "enum": ["base64", "quoted-printable"] } }
                                            }
                                        },
                                        "nonStringHeader": {
                                            "headers": {
                                                "Content-Transfer-Encoding": { "schema": { "enum": [1] } }
                                            }
                                        },
                                        "nonStringConst": {
                                            "headers": {
                                                "Content-Transfer-Encoding": { "schema": { "const": 1 } }
                                            }
                                        },
                                        "badComposition": {
                                            "headers": {
                                                "Content-Transfer-Encoding": { "schema": { "const": "8bit" } }
                                            }
                                        },
                                        "matching": {
                                            "headers": {
                                                "Content-Transfer-Encoding": { "schema": { "enum": ["7bit", "binary"] } }
                                            }
                                        },
                                        "unconstrained": {
                                            "headers": {
                                                "Content-Transfer-Encoding": { "schema": {} }
                                            }
                                        },
                                        "broadCaller": {
                                            "headers": {
                                                "Content-Transfer-Encoding": { "schema": { "enum": ["7bit", "base64"] } }
                                            }
                                        }
                                    }
                                }
                            }
                        },
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });
        let diagnostics = client_diagnostics(&document);

        let diagnostics = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == "OASTS5102")
            .collect::<Vec<_>>();
        assert_eq!(diagnostics.len(), 4);
        assert!(
            diagnostics
                .iter()
                .all(|diagnostic| diagnostic.severity == Severity::Warning)
        );
    }

    #[test]
    fn oasts1415_allows_unconstrained_and_admitted_cte_schemas() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/cte": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "multipart/form-data": {
                                    "schema": {
                                        "type": "object",
                                        "properties": {
                                            "unconstrained": { "type": "string" },
                                            "mixed": { "type": "string" },
                                            "admitted": { "type": "string" }
                                        }
                                    },
                                    "encoding": {
                                        "unconstrained": {
                                            "headers": {
                                                "Content-Transfer-Encoding": { "schema": { "type": "string" } }
                                            }
                                        },
                                        "mixed": {
                                            "headers": {
                                                "Content-Transfer-Encoding": { "schema": { "enum": ["7bit", "base64"] } }
                                            }
                                        },
                                        "admitted": {
                                            "headers": {
                                                "Content-Transfer-Encoding": { "schema": { "enum": ["7bit", "8bit"] } }
                                            }
                                        }
                                    }
                                }
                            }
                        },
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });
        let diagnostics = client_diagnostics(&document);

        let diagnostics = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == "OASTS5102")
            .collect::<Vec<_>>();
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].severity, Severity::Warning);
    }

    #[test]
    fn oasts1415_skips_unevaluable_cte_composition_after_oasts1103() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/cte": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "multipart/form-data": {
                                    "schema": {
                                        "type": "object",
                                        "properties": {
                                            "field": { "type": "string", "contentEncoding": "7bit" }
                                        }
                                    },
                                    "encoding": {
                                        "field": {
                                            "headers": {
                                                "Content-Transfer-Encoding": {
                                                    "schema": { "if": { "const": "8bit" } }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        },
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });
        let (_temp, analyzed, config, mut sink) = analyzed_with_diagnostics(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let _ = build_client_model(&analyzed, &config, &mut sink);
        let diagnostics = sink.into_sorted_vec();

        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == "OASTS2201")
        );
        assert!(
            diagnostics
                .iter()
                .all(|diagnostic| diagnostic.code != "OASTS5102")
        );
    }

    #[test]
    fn oasts1416_rejects_incompatible_content_disposition_schema() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/disposition": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "multipart/form-data": {
                                    "schema": {
                                        "type": "object",
                                        "properties": {
                                            "wrong": { "type": "string" },
                                            "right": { "type": "string" },
                                            "open": { "type": "string" }
                                        }
                                    },
                                    "encoding": {
                                        "wrong": {
                                            "headers": {
                                                "Content-Disposition": { "schema": { "const": "attachment" } }
                                            }
                                        },
                                        "right": {
                                            "headers": {
                                                "Content-Disposition": { "schema": { "const": "form-data; name=\"right\"" } }
                                            }
                                        },
                                        "open": {
                                            "headers": {
                                                "Content-Disposition": { "schema": { "type": "string" } }
                                            }
                                        }
                                    }
                                }
                            }
                        },
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });
        let diagnostics = client_diagnostics(&document);

        assert_eq!(
            diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.code == "OASTS5103")
                .count(),
            1
        );
    }

    #[test]
    fn a_30_content_disposition_const_falls_back_to_its_declared_string_type() {
        // OpenAPI 3.0 has no `const`, so the keyword is dropped and the declared `type: string` is
        // the whole schema — which admits the encoder-owned value, and refusing it would refuse a
        // header the document never actually constrained. The 3.1 row is the contrast: there the
        // same document really does pin the header to a value the encoder never writes.
        let document = |version: &str| {
            json!({
                "openapi": version,
                "paths": {
                    "/disposition": {
                        "post": {
                            "requestBody": {
                                "content": {
                                    "multipart/form-data": {
                                        "schema": {
                                            "type": "object",
                                            "properties": { "file": { "type": "string" } }
                                        },
                                        "encoding": {
                                            "file": {
                                                "headers": {
                                                    "Content-Disposition": {
                                                        "schema": {
                                                            "type": "string",
                                                            "const": "attachment"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            },
                            "responses": { "204": { "description": "ok" } }
                        }
                    }
                }
            })
        };
        let refused = |version: &str| {
            client_diagnostics(&document(version))
                .iter()
                .filter(|diagnostic| diagnostic.code == "OASTS5103")
                .count()
        };
        assert_eq!(refused("3.0.3"), 0);
        assert_eq!(refused("3.1.0"), 1);
    }

    #[test]
    fn oasts1417_warns_for_headers_outside_rfc7578_set() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/headers": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "multipart/form-data": {
                                    "schema": {
                                        "type": "object",
                                        "properties": { "field": { "type": "string" } }
                                    },
                                    "encoding": {
                                        "field": {
                                            "headers": {
                                                "X-Custom": { "schema": { "type": "string" } },
                                                "Content-Type": { "schema": { "type": "string" } },
                                                "Content-Disposition": { "schema": { "type": "string" } },
                                                "Content-Transfer-Encoding": { "schema": { "enum": ["7bit"] } }
                                            }
                                        }
                                    }
                                }
                            }
                        },
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });
        let diagnostics = client_diagnostics(&document);

        let diagnostics = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == "OASTS5104")
            .collect::<Vec<_>>();
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].severity, Severity::Warning);
        assert_eq!(
            diagnostics[0].message,
            "multipart field 'field' declares header 'X-Custom', but it is never emitted because RFC 7578 §4.8 permits only Content-Disposition, Content-Type, and Content-Transfer-Encoding part headers"
        );
    }

    #[test]
    fn oasts1418_validates_declared_encoding_content_types_as_rfc9110() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/media": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "multipart/form-data": {
                                    "schema": {
                                        "type": "object",
                                        "properties": {
                                            "valid": { "type": "string" },
                                            "badWhitespace": { "type": "string" },
                                            "badControl": { "type": "string" },
                                            "badNonAscii": { "type": "string" },
                                            "badDuplicate": { "type": "string" },
                                            "badSyntax": { "type": "string" },
                                            "badUnterminated": { "type": "string" }
                                        }
                                    },
                                    "encoding": {
                                        "valid": { "contentType": "Application/JSON; note=\"a,b\", image/*" },
                                        "badWhitespace": { "contentType": "text/plain; charset = utf-8" },
                                        "badControl": { "contentType": "text/plain; note=\"bad\u{0001}value\"" },
                                        "badNonAscii": { "contentType": "text/plain; note=\"café\"" },
                                        "badDuplicate": { "contentType": "application/json; charset=utf-8; Charset=utf-16" },
                                        "badSyntax": { "contentType": "missing-slash" },
                                        "badUnterminated": { "contentType": "application/json; note=\"a,b" }
                                    }
                                }
                            }
                        },
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });
        let diagnostics = client_diagnostics(&document);

        assert_eq!(
            diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.code == "OASTS5105")
                .count(),
            6
        );
    }

    #[test]
    fn oasts1423_rejects_binary_urlencoded_field() {
        // A urlencoded body is text-only, so a field whose default part media is binary (3.0
        // format:binary, 3.1 schemaless) cannot be represented; a base64url string can and must not
        // fire. An explicit `encoding.contentType` does not make a binary schema representable in a
        // text format, so the check fires on both content paths — the `*Explicit` fields below carry
        // one and must still be flagged.
        let document30 = json!({
            "openapi": "3.0.3",
            "paths": {
                "/forms": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "application/x-www-form-urlencoded": {
                                    "schema": {
                                        "type": "object",
                                        "properties": {
                                            "raw": { "type": "string", "format": "binary" },
                                            "rawExplicit": { "type": "string", "format": "binary" }
                                        }
                                    },
                                    "encoding": {
                                        "rawExplicit": { "contentType": "application/octet-stream" }
                                    }
                                }
                            }
                        },
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });
        let document31 = json!({
            "openapi": "3.1.0",
            "paths": {
                "/forms": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "application/x-www-form-urlencoded": {
                                    "schema": {
                                        "type": "object",
                                        "properties": {
                                            "anything": {},
                                            "encoded": { "type": "string", "contentEncoding": "base64url" },
                                            "anythingExplicit": {},
                                            "iconExplicit": { "type": "string", "contentEncoding": "base64url" },
                                            "encodedExplicit": { "contentEncoding": "base64url" }
                                        }
                                    },
                                    "encoding": {
                                        "anythingExplicit": { "contentType": "application/octet-stream" },
                                        "iconExplicit": { "contentType": "image/png" },
                                        "encodedExplicit": { "contentType": "image/png" }
                                    }
                                }
                            }
                        },
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });

        let flagged = |document: &Value| -> Vec<Diagnostic> {
            client_diagnostics(document)
                .into_iter()
                .filter(|diagnostic| diagnostic.code == "OASTS5107")
                .collect()
        };
        let names = |diagnostics: &[Diagnostic]| -> Vec<String> {
            diagnostics
                .iter()
                .map(|diagnostic| diagnostic.message.clone())
                .collect()
        };
        // 3.0 `raw` + `rawExplicit`, 3.1 `anything` + `anythingExplicit`. The base64url string
        // fields (`encoded`, `iconExplicit`) and the schemaless-with-contentEncoding field
        // (`encodedExplicit`, admitted via Fix 1) are representable and must not fire. Asserting the
        // per-document counts and the exact flagged field names — not just the total — pins that the
        // check fires on the right fields, not merely the right number.
        let doc30 = flagged(&document30);
        let doc31 = flagged(&document31);
        assert_eq!(doc30.len(), 2);
        assert_eq!(doc31.len(), 2);
        assert!(
            doc30
                .iter()
                .chain(&doc31)
                .all(|diagnostic| diagnostic.severity == Severity::Error)
        );
        for (name, messages) in [
            ("'raw'", names(&doc30)),
            ("'rawExplicit'", names(&doc30)),
            ("'anything'", names(&doc31)),
            ("'anythingExplicit'", names(&doc31)),
        ] {
            assert!(
                messages.iter().any(|message| message.contains(name)),
                "missing {name}"
            );
        }
    }

    #[test]
    fn oasts1424_rejects_text_media_on_structured_urlencoded_field() {
        // A urlencoded object (or array of objects) under a text media type has no wire
        // representation: the form-explode serializer drops an object's field name and throws on an
        // array of objects. Only structured shapes fire; a string under text/plain and an object
        // under a media that classifies JSON are both representable and must not.
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/forms": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "application/x-www-form-urlencoded": {
                                    "schema": {
                                        "type": "object",
                                        "properties": {
                                            "obj": { "type": "object" },
                                            "arr": { "type": "array", "items": { "type": "object" } },
                                            "objOctet": { "type": "object" },
                                            "str": { "type": "string" }
                                        }
                                    },
                                    "encoding": {
                                        "obj": { "contentType": "text/plain" },
                                        "arr": { "contentType": "text/plain" },
                                        "objOctet": { "contentType": "application/octet-stream" },
                                        "str": { "contentType": "text/plain" }
                                    }
                                }
                            }
                        },
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });
        let flagged = client_diagnostics(&document)
            .into_iter()
            .filter(|diagnostic| diagnostic.code == "OASTS5108")
            .collect::<Vec<_>>();
        // Only `obj` and `arr` are structured-under-text; `objOctet` classifies JSON and `str` is
        // text-representable.
        assert_eq!(flagged.len(), 2);
        assert!(
            flagged
                .iter()
                .all(|diagnostic| diagnostic.severity == Severity::Error)
        );
        assert!(
            flagged
                .iter()
                .any(|diagnostic| diagnostic.message.contains("'obj'"))
        );
        assert!(
            flagged
                .iter()
                .any(|diagnostic| diagnostic.message.contains("'arr'"))
        );
    }

    #[test]
    fn oasts1419_rejects_illegal_or_shape_ambiguous_parameter_styles() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/styles/{pathForm}/{pathOk}": {
                    "get": {
                        "parameters": [
                            { "name": "pathForm", "in": "path", "required": true, "style": "form", "schema": { "type": "string" } },
                            { "name": "pathOk", "in": "path", "required": true, "style": "simple", "schema": { "type": "string" } },
                            { "name": "querySimple", "in": "query", "style": "simple", "schema": { "type": "string" } },
                            { "name": "headerForm", "in": "header", "style": "form", "schema": { "type": "string" } },
                            { "name": "spaceExploded", "in": "query", "style": "spaceDelimited", "explode": true, "schema": { "type": "array", "items": { "type": "string" } } },
                            { "name": "spaceObject", "in": "query", "style": "spaceDelimited", "explode": false, "schema": { "type": "object" } },
                            { "name": "pipeOk", "in": "query", "style": "pipeDelimited", "explode": false, "schema": { "type": "array", "items": { "type": "string" } } },
                            { "name": "deepFalse", "in": "query", "style": "deepObject", "explode": false, "schema": { "type": "object" } },
                            { "name": "deepArray", "in": "query", "style": "deepObject", "explode": true, "schema": { "type": "array", "items": { "type": "string" } } },
                            { "name": "deepOk", "in": "query", "style": "deepObject", "explode": true, "schema": { "type": "object" } }
                        ],
                        "responses": { "200": { "description": "ok" } }
                    }
                }
            }
        });
        let diagnostics = client_diagnostics(&document);

        assert_eq!(
            diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.code == "OASTS5004")
                .count(),
            5
        );
    }

    /// The three deepObject schema shapes real documents use, in one operation.
    fn deep_object_document() -> Value {
        json!({
            "openapi": "3.1.0",
            "paths": {
                "/search": {
                    "get": {
                        "parameters": [
                            { "name": "filter", "in": "query", "style": "deepObject", "schema": { "type": "object" } },
                            { "name": "tags", "in": "query", "style": "deepObject", "schema": { "type": "array", "items": { "type": "string" } } },
                            { "name": "raw", "in": "query", "style": "deepObject", "schema": {} },
                            { "name": "label", "in": "query", "style": "deepObject", "schema": { "type": "string" } }
                        ],
                        "responses": { "200": { "description": "ok" } }
                    }
                }
            }
        })
    }

    fn deep_object_plan(
        document: &Value,
        deep_object: DeepObjectEncoding,
    ) -> (Vec<(String, HelperId)>, Vec<Diagnostic>) {
        let (_temp, analyzed, mut config) = analyzed(
            document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        config.compat.deep_object_encoding = deep_object;
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);
        let helpers = model.operations[0]
            .param_plans
            .iter()
            .map(|plan| (plan.name.clone(), plan.resolved.helper))
            .collect();
        (helpers, sink.into_sorted_vec())
    }

    #[test]
    fn strict_deep_object_admits_only_object_schemas() {
        let (helpers, diagnostics) =
            deep_object_plan(&deep_object_document(), DeepObjectEncoding::Strict);
        let rejected = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == "OASTS5004")
            .count();
        assert_eq!(rejected, 3, "{diagnostics:#?}");
        // Only the object-typed parameter survives the strict gate.
        assert!(
            helpers
                .iter()
                .all(|(_, helper)| *helper == HelperId::QueryDeepObject),
            "{helpers:?}"
        );
    }

    /// The strict rejection is the one a user can lift without editing the document, so it is the
    /// one that has to say so. Every other rejection must stay silent about compat — pointing a
    /// reader at a switch that would not have helped is worse than saying nothing.
    #[test]
    fn strict_deep_object_rejection_names_the_compat_setting() {
        let (_, diagnostics) =
            deep_object_plan(&deep_object_document(), DeepObjectEncoding::Strict);
        let deep_object: Vec<_> = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == "OASTS5004")
            .collect();
        assert!(
            deep_object.iter().all(|diagnostic| diagnostic
                .message
                .contains("compat.deepObjectEncoding: extended")),
            "{deep_object:#?}"
        );

        let unrelated = client_diagnostics(&json!({
            "openapi": "3.1.0",
            "paths": {
                "/styles": {
                    "get": {
                        "parameters": [
                            { "name": "querySimple", "in": "query", "style": "simple", "schema": { "type": "string" } }
                        ],
                        "responses": { "200": { "description": "ok" } }
                    }
                }
            }
        }));
        let illegal_style = unrelated
            .iter()
            .find(|diagnostic| diagnostic.code == "OASTS5004")
            .expect("an illegal query style is still rejected");
        assert!(
            !illegal_style.message.contains("compat"),
            "{illegal_style:#?}"
        );
    }

    #[test]
    fn extended_deep_object_admits_every_schema_shape() {
        let (helpers, diagnostics) =
            deep_object_plan(&deep_object_document(), DeepObjectEncoding::Extended);
        // Bracket-path encoding is total over shapes, so the schema's type stops rejecting anything
        // and the operation plans clean.
        assert!(diagnostics.is_empty());
        assert_eq!(
            helpers,
            vec![
                ("filter".to_owned(), HelperId::QueryDeepObject),
                ("tags".to_owned(), HelperId::QueryDeepObjectExtended),
                ("raw".to_owned(), HelperId::QueryDeepObjectExtended),
                ("label".to_owned(), HelperId::QueryDeepObjectExtended),
            ]
        );
    }

    #[test]
    fn extended_deep_object_leaves_explode_handling_alone() {
        // `explode: false` with deepObject is undefined in OpenAPI and is a different question from
        // the schema's type, so `compat` must not touch it.
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/search": {
                    "get": {
                        "parameters": [
                            { "name": "tags", "in": "query", "style": "deepObject", "explode": false, "schema": { "type": "array", "items": { "type": "string" } } }
                        ],
                        "responses": { "200": { "description": "ok" } }
                    }
                }
            }
        });
        for encoding in [DeepObjectEncoding::Strict, DeepObjectEncoding::Extended] {
            let (_, diagnostics) = deep_object_plan(&document, encoding);
            assert!(
                diagnostics
                    .iter()
                    .any(|diagnostic| diagnostic.code == CODE_DEEP_OBJECT_FALSE_EXPLODE),
                "{encoding:?}: {diagnostics:#?}"
            );
        }
    }

    #[test]
    fn deep_object_explode_defaults_true_and_explicit_false_warns() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/search": {
                    "get": {
                        "parameters": [
                            { "name": "omitted", "in": "query", "style": "deepObject", "schema": { "type": "object" } },
                            { "name": "disabled", "in": "query", "style": "deepObject", "explode": false, "schema": { "type": "object" } },
                            { "name": "enabled", "in": "query", "style": "deepObject", "explode": true, "schema": { "type": "object" } }
                        ],
                        "responses": { "200": { "description": "ok" } }
                    }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);

        assert_eq!(
            model.operations[0]
                .param_plans
                .iter()
                .map(|plan| (plan.resolved.explode, plan.resolved.helper))
                .collect::<Vec<_>>(),
            [
                (true, HelperId::QueryDeepObject),
                (false, HelperId::QueryDeepObject),
                (true, HelperId::QueryDeepObject),
            ]
        );
        assert_eq!(sink.as_slice().len(), 1, "{:#?}", sink.as_slice());
        let diagnostic = &sink.as_slice()[0];
        assert_eq!(diagnostic.code, "OASTS5005");
        assert_eq!(diagnostic.severity, Severity::Warning);
        assert_eq!(
            diagnostic.message,
            "explode: false with deepObject is undefined in OAS; treating as deepObject"
        );
    }

    #[test]
    fn urlencoded_style_with_contenttype_warns_1425() {
        for version in ["3.0.3", "3.1.0"] {
            let document = json!({
                "openapi": version,
                "paths": { "/forms": { "post": {
                    "requestBody": { "content": {
                        "application/x-www-form-urlencoded": {
                            "schema": { "type": "object", "properties": { "field": { "type": "string" } } },
                            "encoding": { "field": { "style": "form", "contentType": "text/plain" } }
                        }
                    }},
                    "responses": { "204": { "description": "ok" } }
                }}}
            });
            let diagnostics = client_diagnostics(&document);
            let diagnostic = diagnostics
                .iter()
                .find(|diagnostic| diagnostic.code == CODE_URLENCODED_CONTENT_TYPE_IGNORED)
                .expect("OASTS5109 diagnostic");
            assert_eq!(diagnostic.severity, Severity::Warning);
            assert_eq!(
                diagnostic.json_pointer.as_deref(),
                Some(
                    "/paths/~1forms/post/requestBody/content/application~1x-www-form-urlencoded/encoding/field"
                )
            );
            assert_eq!(
                diagnostic.message,
                "urlencoded field 'field' declares explicit serialization so encoding.contentType is ignored"
            );
        }
    }

    #[test]
    fn urlencoded_style_without_contenttype_no_warning() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": { "/forms": { "post": {
                "requestBody": { "content": {
                    "application/x-www-form-urlencoded": {
                        "schema": { "type": "object", "properties": { "field": { "type": "string" } } },
                        "encoding": { "field": { "style": "form" } }
                    }
                }},
                "responses": { "204": { "description": "ok" } }
            }}}
        });
        let diagnostics = client_diagnostics(&document);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    }

    #[test]
    fn urlencoded_contenttype_without_style_no_warning() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": { "/forms": { "post": {
                "requestBody": { "content": {
                    "application/x-www-form-urlencoded": {
                        "schema": { "type": "object", "properties": { "field": { "type": "string" } } },
                        "encoding": { "field": { "contentType": "text/plain" } }
                    }
                }},
                "responses": { "204": { "description": "ok" } }
            }}}
        });
        let diagnostics = client_diagnostics(&document);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    }

    #[test]
    fn multipart_30_style_keywords_warn_1426() {
        let document = json!({
            "openapi": "3.0.3",
            "paths": { "/forms": { "post": {
                "requestBody": { "content": {
                    "multipart/form-data": {
                        "schema": { "type": "object", "properties": {
                            "styled": { "type": "string" },
                            "exploded": { "type": "string" },
                            "reserved": { "type": "string" }
                        }},
                        "encoding": {
                            "styled": { "style": "form" },
                            "exploded": { "explode": true },
                            "reserved": { "allowReserved": true }
                        }
                    }
                }},
                "responses": { "204": { "description": "ok" } }
            }}}
        });
        let diagnostics = client_diagnostics(&document);
        let warnings = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == CODE_MULTIPART_30_STYLE_IGNORED)
            .collect::<Vec<_>>();
        assert_eq!(warnings.len(), 3);
        for field in ["styled", "exploded", "reserved"] {
            let diagnostic = warnings
                .iter()
                .find(|diagnostic| {
                    diagnostic
                        .json_pointer
                        .as_deref()
                        .is_some_and(|pointer| pointer.ends_with(&format!("/encoding/{field}")))
                })
                .expect("field warning");
            assert_eq!(diagnostic.severity, Severity::Warning);
            assert_eq!(
                diagnostic.message,
                "multipart encoding style keywords apply only to urlencoded bodies in OpenAPI 3.0 and are ignored"
            );
        }
    }

    #[test]
    fn multipart_31_style_keywords_no_1426() {
        for version in ["3.1.0", "3.2.0"] {
            let document = json!({
                "openapi": version,
                "paths": { "/forms": { "post": {
                    "requestBody": { "content": {
                        "multipart/form-data": {
                            "schema": { "type": "object", "properties": { "field": { "type": "string" } } },
                            "encoding": { "field": { "style": "form", "explode": true, "allowReserved": true } }
                        }
                    }},
                    "responses": { "204": { "description": "ok" } }
                }}}
            });
            let diagnostics = client_diagnostics(&document);
            assert!(diagnostics.is_empty(), "{version}: {diagnostics:#?}");
        }
    }

    #[test]
    fn oasts1427_rejects_undefined_multipart_style_combinations() {
        for version in ["3.1.0", "3.2.0"] {
            rejects_undefined_multipart_style_combinations(version);
        }
    }

    fn rejects_undefined_multipart_style_combinations(version: &str) {
        // Four ways a 3.1 multipart field can have no defined per-part serialization: an array
        // explicitly opting out of the repeated-parts default (`explode: false`), an array under a
        // delimited/deep style (which multipart never defines, unlike urlencoded), an array whose
        // items are objects even under the otherwise-supported form+explode:true pair, and an
        // object with any explicit style keyword at all.
        let document = json!({
            "openapi": version,
            "paths": { "/forms": { "post": {
                "requestBody": { "content": {
                    "multipart/form-data": {
                        "schema": { "type": "object", "properties": {
                            "arrForm": { "type": "array", "items": { "type": "string" } },
                            "arrDeep": { "type": "array", "items": { "type": "string" } },
                            "arrObjItems": { "type": "array", "items": { "type": "object" } },
                            "objStyled": { "type": "object" }
                        }},
                        "encoding": {
                            "arrForm": { "style": "form", "explode": false },
                            "arrDeep": { "style": "deepObject" },
                            "arrObjItems": { "style": "form", "explode": true },
                            "objStyled": { "style": "form" }
                        }
                    }
                }},
                "responses": { "204": { "description": "ok" } }
            }}}
        });
        let flagged = client_diagnostics(&document)
            .into_iter()
            .filter(|diagnostic| diagnostic.code == CODE_MULTIPART_STYLE_UNDEFINED)
            .collect::<Vec<_>>();
        for field in ["arrForm", "arrDeep", "arrObjItems", "objStyled"] {
            assert_eq!(
                flagged
                    .iter()
                    .filter(|diagnostic| diagnostic
                        .json_pointer
                        .as_deref()
                        .is_some_and(|pointer| pointer.ends_with(&format!("/encoding/{field}"))))
                    .count(),
                1,
                "expected exactly one OASTS5112 for '{field}'"
            );
        }
        for (field, rendering) in [
            ("arrForm", "Form/explode=false"),
            ("arrDeep", "DeepObject/explode=false"),
            ("arrObjItems", "Form/explode=true"),
            ("objStyled", "Form/explode=true"),
        ] {
            let diagnostic = flagged
                .iter()
                .find(|diagnostic| {
                    diagnostic
                        .json_pointer
                        .as_deref()
                        .is_some_and(|pointer| pointer.ends_with(&format!("/encoding/{field}")))
                })
                .expect("field diagnostic");
            assert!(
                diagnostic.message.contains(rendering),
                "'{field}' message missing {rendering:?}: {}",
                diagnostic.message
            );
            assert!(
                diagnostic
                    .message
                    .contains("use encoding.contentType instead")
            );
        }
    }

    /// The conjunction lowering (allOf/$ref/applicator coexistence) resolves an allOf-of-objects
    /// schema to a `Domain::OBJECT` projection without ever producing a `SchemaNode::Object` node.
    /// The admission matrix classifies via `default_part_media`'s own domain-projection catch-all,
    /// so this still reports OASTS5112 instead of silently falling through as unclassified.
    #[test]
    fn allof_object_conjunction_with_style_is_rejected() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": { "/forms": { "post": {
                "requestBody": { "content": {
                    "multipart/form-data": {
                        "schema": { "type": "object", "properties": {
                            "meta": {
                                "allOf": [
                                    { "type": "object", "properties": { "a": { "type": "string" } } },
                                    { "type": "object", "properties": { "b": { "type": "string" } } }
                                ]
                            }
                        }},
                        "encoding": { "meta": { "style": "form" } }
                    }
                }},
                "responses": { "204": { "description": "ok" } }
            }}}
        });
        let flagged = client_diagnostics(&document)
            .into_iter()
            .filter(|diagnostic| diagnostic.code == CODE_MULTIPART_STYLE_UNDEFINED)
            .collect::<Vec<_>>();
        assert_eq!(flagged.len(), 1, "{flagged:#?}");
        assert!(flagged[0].message.contains("'meta'"));
    }

    /// A schemaless 3.1 field is the only way to express a binary upload in that version
    /// (`default_part_media`'s dedicated arm), and it projects to `Domain::FULL` — which includes
    /// the `OBJECT` bit. The admission matrix must classify it by `default_part_media`'s actual
    /// media (`application/octet-stream`, not JSON), not by domain-bit containment, or this
    /// passthrough case would be misclassified as object-shaped and rejected.
    #[test]
    fn binary_primitive_multipart_field_with_style_no_oasts1427() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": { "/uploads": { "post": {
                "requestBody": { "content": {
                    "multipart/form-data": {
                        "schema": { "type": "object", "properties": {
                            "file": {}
                        }},
                        "encoding": { "file": { "style": "form" } }
                    }
                }},
                "responses": { "204": { "description": "ok" } }
            }}}
        });
        // Schemaless + styled produces no diagnostic of any kind: it is fully admitted.
        assert!(client_diagnostics(&document).is_empty());
    }

    /// OASTS5112 is 3.1-only: 3.0 multipart style keywords are already warn-ignored by OASTS5111, so
    /// the same object+style shape in a 3.0 document must not additionally report OASTS5112.
    #[test]
    fn oasts1427_does_not_fire_on_30_documents() {
        let document = json!({
            "openapi": "3.0.3",
            "paths": { "/forms": { "post": {
                "requestBody": { "content": {
                    "multipart/form-data": {
                        "schema": { "type": "object", "properties": {
                            "meta": { "type": "object" }
                        }},
                        "encoding": { "meta": { "style": "form" } }
                    }
                }},
                "responses": { "204": { "description": "ok" } }
            }}}
        });
        let diagnostics = client_diagnostics(&document);
        // OASTS5111 (the 3.0 multipart style warning) is expected on this exact shape, so the
        // diagnostics list here is never empty — the `.filter()` below always has a non-empty
        // source to iterate.
        diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == CODE_MULTIPART_30_STYLE_IGNORED)
            .expect("OASTS5111 diagnostic");
        let oasts1427 = diagnostics
            .into_iter()
            .filter(|diagnostic| diagnostic.code == CODE_MULTIPART_STYLE_UNDEFINED)
            .collect::<Vec<_>>();
        assert!(oasts1427.is_empty(), "{oasts1427:#?}");
    }

    #[test]
    fn oasts1419_applies_restricted_styles_to_encoding_objects() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/encoding-styles": {
                    "post": {
                        "requestBody": {
                            "content": {
                                "application/x-www-form-urlencoded": {
                                    "schema": {
                                        "type": "object",
                                        "properties": {
                                            "bad": {
                                                "anyOf": [
                                                    { "type": "array", "items": { "type": "string" } },
                                                    { "type": "object" }
                                                ]
                                            },
                                            "good": { "type": "array", "items": { "type": "string" } },
                                            "ignoredMedia": { "type": "string" }
                                        }
                                    },
                                    "encoding": {
                                        "bad": { "style": "spaceDelimited", "explode": false },
                                        "good": { "style": "pipeDelimited", "explode": false },
                                        "ignoredMedia": { "style": "form", "contentType": "malformed" }
                                    }
                                }
                            }
                        },
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });
        let diagnostics = client_diagnostics(&document);

        assert_eq!(
            diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.code == "OASTS5004")
                .count(),
            1
        );
        assert!(
            !diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == "OASTS5105")
        );
    }

    #[test]
    fn oasts1420_only_rejects_an_out_of_range_server_index() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/missing": {
                    "get": { "responses": { "200": { "description": "missing index" } } }
                },
                "/relative": {
                    "get": {
                        "servers": [
                            { "url": "https://zero.example.test" },
                            { "url": "/{version}", "variables": { "version": { "default": "v1" } } }
                        ],
                        "responses": { "200": { "description": "relative" } }
                    }
                },
                "/valid": {
                    "get": {
                        "servers": [
                            { "url": "https://zero.example.test" },
                            { "url": "https://{host}/v1", "variables": { "host": { "default": "api.example.test" } } }
                        ],
                        "responses": { "200": { "description": "valid" } }
                    }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({
                "authEnforcement": "types",
                "baseUrl": { "source": "server", "index": 1 }
            }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);
        let diagnostics = sink.into_sorted_vec();

        assert!(model.base_url_required);
        assert_eq!(
            diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.code == "OASTS5301")
                .count(),
            1
        );
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.code == "OASTS5301"
                && diagnostic
                    .message
                    .contains("operation has no effective server at index 1")
        }));
    }

    #[test]
    fn operation_empty_servers_inherits_the_synthesized_root_server() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/status": {
                    "get": {
                        "servers": [],
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({
                "authEnforcement": "types",
                "baseUrl": { "source": "server", "index": 0 }
            }),
        );

        assert_eq!(analyzed.ir.root_servers.len(), 1);
        assert_eq!(analyzed.ir.root_servers[0].url, "/");
        assert!(analyzed.ir.operations[0].servers.is_empty());

        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);

        assert!(matches!(
            &model.operations[0].base_url,
            BaseUrlPlan::Server { index: 0, servers }
                if servers.len() == 1
                    && servers[0].url == "/"
                    && servers[0].variables.is_empty()
        ));
        assert!(model.base_url_required);
        assert!(sink.as_slice().is_empty());
    }

    #[test]
    fn absolute_server_urls_do_not_require_a_transport_base_url() {
        let document = json!({
            "openapi": "3.1.0",
            "servers": [{ "url": "https://{host}/v1", "variables": {
                "host": { "default": "api.example.test" }
            }}],
            "paths": {
                "/status": {
                    "get": { "responses": { "204": { "description": "ok" } } }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({
                "authEnforcement": "types",
                "baseUrl": { "source": "server", "index": 0 }
            }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);

        assert!(!model.base_url_required);
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
    }

    #[test]
    fn any_relative_effective_server_requires_a_transport_base_url() {
        let document = json!({
            "openapi": "3.1.0",
            "servers": [
                { "url": "https://api.example.test/v1" },
                { "url": "/api/{version}", "variables": {
                    "version": { "default": "v2" }
                }}
            ],
            "paths": {
                "/status": {
                    "get": { "responses": { "204": { "description": "ok" } } }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({
                "authEnforcement": "types",
                "baseUrl": { "source": "server", "index": 0 }
            }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);

        assert!(model.base_url_required);
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
    }

    #[test]
    fn oauth2_empty_flows_warn_and_remain_a_token_auth_alternative() {
        let document = json!({
            "openapi": "3.1.1",
            "components": { "securitySchemes": {
                "oauth": { "type": "oauth2", "flows": {} }
            }},
            "security": [{ "oauth": [] }],
            "paths": {
                "/secured": {
                    "get": { "responses": { "204": { "description": "ok" } } }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);
        let diagnostic = sink
            .as_slice()
            .iter()
            .find(|diagnostic| diagnostic.code == CODE_OAUTH2_EMPTY_FLOWS)
            .expect("empty OAuth2 flows diagnostic");
        assert_eq!(diagnostic.severity, Severity::Warning);
        assert_eq!(
            diagnostic.json_pointer.as_deref(),
            Some("/components/securitySchemes/oauth")
        );
        assert_eq!(diagnostic.message, "oauth2 scheme declares no flows");
        assert!(!sink.has_errors());
        assert!(matches!(
            model.operations[0].auth_plan.as_slice(),
            [alternative]
                if matches!(
                    alternative.as_slice(),
                    [AuthSchemeUse { name, kind: AuthKind::OAuth2, scopes }]
                        if name == "oauth" && scopes.is_empty()
                )
        ));
        assert_eq!(model.operations[0].credential_headers, ["authorization"]);
    }

    #[test]
    fn oauth2_missing_flows_still_errors_1435() {
        let document = json!({
            "openapi": "3.1.1",
            "components": { "securitySchemes": {
                "oauth": { "type": "oauth2" }
            }}
        });
        let diagnostics = client_diagnostics(&document);
        let diagnostic = diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == CODE_OAUTH2_EMPTY_FLOWS)
            .expect("missing OAuth2 flows diagnostic");
        assert_eq!(diagnostic.severity, Severity::Error);
        assert_eq!(
            diagnostic.json_pointer.as_deref(),
            Some("/components/securitySchemes/oauth")
        );
        assert_eq!(diagnostic.message, "oauth2 scheme requires flows");
    }

    #[test]
    fn http_scheme_token_errors_1444() {
        // An empty scheme and a non-token scheme are each fatal; a registered generalized token like
        // digest stays clean. One document exercises all three so the flagged set is never empty.
        let document = json!({
            "openapi": "3.1.0",
            "components": { "securitySchemes": {
                "blank": { "type": "http", "scheme": "" },
                "spaced": { "type": "http", "scheme": "my scheme" },
                "digest": { "type": "http", "scheme": "digest" }
            }}
        });
        let diagnostics = client_diagnostics(&document);
        let hits: Vec<&Diagnostic> = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == CODE_HTTP_SCHEME_TOKEN)
            .collect();
        assert_eq!(hits.len(), 2, "{diagnostics:#?}");
        for (pointer, message) in [
            (
                "/components/securitySchemes/blank",
                "http security scheme 'blank' must declare a scheme token",
            ),
            (
                "/components/securitySchemes/spaced",
                "http security scheme 'spaced' scheme 'my scheme' is not an RFC 9110 token",
            ),
        ] {
            let hit = hits
                .iter()
                .find(|diagnostic| diagnostic.json_pointer.as_deref() == Some(pointer))
                .expect("flagged scheme");
            assert_eq!(hit.severity, Severity::Error);
            assert_eq!(hit.message, message);
        }
        // digest is a valid RFC 9110 token, so it is never among the flagged pointers.
        assert!(
            hits.iter()
                .all(|diagnostic| diagnostic.json_pointer.as_deref()
                    != Some("/components/securitySchemes/digest"))
        );
    }

    #[test]
    fn flow_missing_required_url_errors_1436() {
        for (key, fields) in [
            ("implicit", vec!["authorizationUrl"]),
            ("password", vec!["tokenUrl"]),
            ("clientCredentials", vec!["tokenUrl"]),
            ("authorizationCode", vec!["authorizationUrl", "tokenUrl"]),
        ] {
            let mut document = json!({
                "openapi": "3.1.0",
                "components": { "securitySchemes": {
                    "oauth": { "type": "oauth2", "flows": {} }
                }}
            });
            let mut flows = serde_json::Map::new();
            flows.insert(key.to_owned(), json!({ "scopes": {} }));
            document["components"]["securitySchemes"]["oauth"]["flows"] = Value::Object(flows);
            let diagnostics = client_diagnostics(&document);
            let hits = diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.code == CODE_OAUTH2_FLOW_REQUIRED_URL)
                .collect::<Vec<_>>();
            assert_eq!(hits.len(), fields.len(), "{key}: {diagnostics:#?}");
            let pointer = format!("/components/securitySchemes/oauth/flows/{key}");
            for (diagnostic, field) in hits.iter().zip(fields) {
                assert_eq!(diagnostic.severity, Severity::Error);
                assert_eq!(diagnostic.json_pointer.as_deref(), Some(pointer.as_str()));
                assert_eq!(diagnostic.message, format!("{key} flow requires {field}"));
            }
        }
    }

    #[test]
    fn relative_oauth_flow_urls_are_valid_uri_references() {
        for version in ["3.0.4", "3.1.1"] {
            let document = json!({
                "openapi": version,
                "components": { "securitySchemes": {
                    "oauth": {
                        "type": "oauth2",
                        "flows": { "authorizationCode": {
                            "authorizationUrl": "/oauth/authorize",
                            "tokenUrl": "oauth/token?next=%2F",
                            "refreshUrl": "urn:example:refresh",
                            "scopes": {}
                        }}
                    }
                }}
            });
            let diagnostics = client_diagnostics(&document);
            assert!(diagnostics.is_empty());
        }
    }

    #[test]
    fn malformed_oauth_flow_url_errors_1437() {
        let document = json!({
            "openapi": "3.1.1",
            "components": { "securitySchemes": {
                "oauth": {
                    "type": "oauth2",
                    "flows": { "authorizationCode": {
                        "authorizationUrl": "%",
                        "tokenUrl": "/oauth/token",
                        "scopes": {}
                    }}
                }
            }}
        });
        let diagnostics = client_diagnostics(&document);
        let diagnostic = diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == CODE_OAUTH2_FLOW_URL)
            .expect("malformed OAuth2 flow URL diagnostic");
        assert_eq!(diagnostic.severity, Severity::Error);
        assert_eq!(
            diagnostic.json_pointer.as_deref(),
            Some("/components/securitySchemes/oauth/flows/authorizationCode")
        );
        assert_eq!(
            diagnostic.message,
            "authorizationCode authorizationUrl '%' is not an RFC 3986 URI-reference"
        );
    }

    #[test]
    fn relative_openidconnect_url_is_a_valid_uri_reference() {
        for version in ["3.0.4", "3.1.1"] {
            let document = json!({
                "openapi": version,
                "components": { "securitySchemes": {
                    "oidc": {
                        "type": "openIdConnect",
                        "openIdConnectUrl": "/.well-known/openid-configuration"
                    }
                }}
            });
            let diagnostics = client_diagnostics(&document);
            assert!(diagnostics.is_empty());
        }
    }

    #[test]
    fn openidconnect_url_missing_or_malformed_errors_1439() {
        let document = json!({
            "openapi": "3.1.1",
            "components": { "securitySchemes": {
                "missing": { "type": "openIdConnect" },
                "malformed": {
                    "type": "openIdConnect",
                    "openIdConnectUrl": "%"
                }
            }}
        });
        let diagnostics = client_diagnostics(&document);
        let missing = diagnostics
            .iter()
            .find(|diagnostic| {
                diagnostic.message == "openIdConnect scheme requires openIdConnectUrl"
            })
            .expect("missing OpenID Connect URL diagnostic");
        assert_eq!(missing.code, CODE_OPENID_CONNECT_URL);
        assert_eq!(missing.severity, Severity::Error);
        assert_eq!(
            missing.json_pointer.as_deref(),
            Some("/components/securitySchemes/missing")
        );
        let malformed = diagnostics
            .iter()
            .find(|diagnostic| {
                diagnostic.message == "openIdConnectUrl '%' is not an RFC 3986 URI-reference"
            })
            .expect("malformed OpenID Connect URL diagnostic");
        assert_eq!(malformed.code, CODE_OPENID_CONNECT_URL);
        assert_eq!(malformed.severity, Severity::Error);
        assert_eq!(
            malformed.json_pointer.as_deref(),
            Some("/components/securitySchemes/malformed")
        );
    }

    #[test]
    fn valid_flows_produce_no_diagnostics() {
        let document = json!({
            "openapi": "3.1.0",
            "components": { "securitySchemes": {
                "oauth": {
                    "type": "oauth2",
                    "flows": {
                        "implicit": {
                            "authorizationUrl": "https://example.test/authorize",
                            "refreshUrl": "https://example.test/refresh",
                            "scopes": {}
                        },
                        "password": {
                            "tokenUrl": "https://example.test/token",
                            "scopes": {}
                        },
                        "clientCredentials": {
                            "tokenUrl": "https://example.test/token",
                            "scopes": {}
                        },
                        "authorizationCode": {
                            "authorizationUrl": "https://example.test/authorize",
                            "tokenUrl": "https://example.test/token",
                            "scopes": {}
                        }
                    }
                },
                "oidc": {
                    "type": "openIdConnect",
                    "openIdConnectUrl": "https://example.test/.well-known/openid-configuration"
                }
            }}
        });
        let diagnostics = client_diagnostics(&document);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    }

    #[test]
    fn auth_plan_distinguishes_secured_anonymous_and_empty_security() {
        let document = json!({
            "openapi": "3.1.0",
            "components": {
                "securitySchemes": {
                    "key": { "type": "apiKey", "in": "query", "name": "key" }
                }
            },
            "paths": {
                "/secured": {
                    "get": {
                        "operationId": "securedOperation",
                        "security": [{ "key": [] }, {}],
                        "responses": { "200": { "description": "ok" } }
                    }
                },
                "/anonymous": {
                    "get": {
                        "operationId": "anonymousOperation",
                        "security": [{}],
                        "responses": { "200": { "description": "ok" } }
                    }
                },
                "/empty": {
                    "get": {
                        "operationId": "emptyOperation",
                        "security": [],
                        "responses": { "200": { "description": "ok" } }
                    }
                }
            }
        });
        let (analyzed, model, sink) = runtime_plan(&document);
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        let plan_for = |id: &str| {
            let index = analyzed
                .ir
                .operations
                .iter()
                .position(|operation| operation.operation_id.as_deref() == Some(id))
                .expect("operation");
            model
                .operations
                .iter()
                .find(|plan| plan.operation_index == index)
                .expect("plan")
                .auth_plan
                .clone()
        };
        assert_eq!(
            plan_for("securedOperation"),
            vec![
                vec![AuthSchemeUse {
                    name: "key".to_owned(),
                    kind: AuthKind::ApiKeyQuery {
                        name: "key".to_owned(),
                    },
                    scopes: Vec::new(),
                }],
                Vec::new(),
            ]
        );
        assert_eq!(plan_for("anonymousOperation"), vec![Vec::new()]);
        assert!(plan_for("emptyOperation").is_empty());
    }

    fn runtime_plan(document: &Value) -> (Analyzed, ClientModel, DiagnosticSink) {
        let (_temp, analyzed, config) = analyzed(
            document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);
        (analyzed, model, sink)
    }

    #[test]
    fn auth_plan_preserves_alternative_member_and_scope_order() {
        let document = json!({
            "openapi": "3.1.0",
            "components": {
                "securitySchemes": {
                    "defaultApiKey": { "type": "apiKey", "in": "header", "name": "api-key" },
                    "app2AppOauth": {
                        "type": "oauth2",
                        "flows": {
                            "clientCredentials": {
                                "tokenUrl": "https://example.test/token",
                                "scopes": { "board:read": "Read the board" }
                            }
                        }
                    }
                }
            },
            "paths": {
                "/board": {
                    "get": {
                        "operationId": "get-board",
                        "security": [
                            { "defaultApiKey": [] },
                            { "app2AppOauth": ["board:read"] }
                        ],
                        "responses": { "200": { "description": "ok" } }
                    }
                }
            }
        });
        let (_analyzed, model, sink) = runtime_plan(&document);
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        assert_eq!(
            model.operations[0].auth_plan,
            vec![
                vec![AuthSchemeUse {
                    name: "defaultApiKey".to_owned(),
                    kind: AuthKind::ApiKeyHeader {
                        name: "api-key".to_owned(),
                    },
                    scopes: Vec::new(),
                }],
                vec![AuthSchemeUse {
                    name: "app2AppOauth".to_owned(),
                    kind: AuthKind::OAuth2,
                    scopes: vec!["board:read".to_owned()],
                }],
            ]
        );
    }

    #[test]
    fn http_scheme_token_matching_is_case_insensitive() {
        for (token, expected) in [
            ("Basic", AuthKind::Basic),
            ("BASIC", AuthKind::Basic),
            ("basic", AuthKind::Basic),
            ("Bearer", AuthKind::Bearer),
            ("bearer", AuthKind::Bearer),
            (
                "Digest",
                AuthKind::HttpScheme {
                    scheme: "Digest".to_owned(),
                },
            ),
            (
                "Negotiate",
                AuthKind::HttpScheme {
                    scheme: "Negotiate".to_owned(),
                },
            ),
        ] {
            let document = json!({
                "openapi": "3.1.0",
                "components": {
                    "securitySchemes": { "h": { "type": "http", "scheme": token } }
                },
                "paths": {
                    "/p": {
                        "get": {
                            "operationId": "op",
                            "security": [{ "h": [] }],
                            "responses": { "200": { "description": "ok" } }
                        }
                    }
                }
            });
            let (_analyzed, model, sink) = runtime_plan(&document);
            assert!(!sink.has_errors(), "token {token}: {:#?}", sink.as_slice());
            assert_eq!(
                model.operations[0].auth_plan,
                vec![vec![AuthSchemeUse {
                    name: "h".to_owned(),
                    kind: expected.clone(),
                    scopes: Vec::new(),
                }]],
                "token {token}"
            );
        }
    }

    #[test]
    fn auth_plan_maps_cookie_and_oauth_scheme_kinds() {
        let document = json!({
            "openapi": "3.1.0",
            "components": {
                "securitySchemes": {
                    "cookieKey": { "type": "apiKey", "in": "cookie", "name": "session" },
                    "oidc": {
                        "type": "openIdConnect",
                        "openIdConnectUrl": "https://auth.example/.well-known/openid-configuration"
                    },
                    "oauthFlow": {
                        "type": "oauth2",
                        "flows": {
                            "clientCredentials": {
                                "tokenUrl": "https://auth.example/token",
                                "scopes": { "scope.a": "a" }
                            }
                        }
                    }
                }
            },
            "paths": {
                "/p": {
                    "get": {
                        "operationId": "op",
                        "security": [{ "cookieKey": [] }, { "oauthFlow": ["scope.a"] }, { "oidc": [] }],
                        "responses": { "200": { "description": "ok" } }
                    }
                }
            }
        });
        let (_analyzed, model, sink) = runtime_plan(&document);
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        assert_eq!(
            model.operations[0].auth_plan,
            vec![
                vec![AuthSchemeUse {
                    name: "cookieKey".to_owned(),
                    kind: AuthKind::ApiKeyCookie {
                        name: "session".to_owned(),
                    },
                    scopes: Vec::new(),
                }],
                vec![AuthSchemeUse {
                    name: "oauthFlow".to_owned(),
                    kind: AuthKind::OAuth2,
                    scopes: vec!["scope.a".to_owned()],
                }],
                vec![AuthSchemeUse {
                    name: "oidc".to_owned(),
                    kind: AuthKind::OpenIdConnect,
                    scopes: Vec::new(),
                }],
            ]
        );
    }

    #[test]
    fn wire_key_pairing_skips_a_keyless_member() {
        // An AND alternative pairing a keyed scheme with mutualTLS: the wire-key collision scan
        // skips the keyless member instead of colliding.
        let document = json!({
            "openapi": "3.1.0",
            "components": {
                "securitySchemes": {
                    "bearerAuth": { "type": "http", "scheme": "bearer" },
                    "mtls": { "type": "mutualTLS" }
                }
            },
            "paths": {
                "/p": {
                    "get": {
                        "operationId": "op",
                        "security": [{ "bearerAuth": [], "mtls": [] }],
                        "responses": { "200": { "description": "ok" } }
                    }
                }
            }
        });
        let (_analyzed, _model, sink) = runtime_plan(&document);
        assert!(sink.as_slice().is_empty(), "{:#?}", sink.as_slice());
    }

    #[test]
    fn mutual_tls_scheme_produces_a_clean_auth_plan() {
        let document = json!({
            "openapi": "3.1.0",
            "components": {
                "securitySchemes": { "mtls": { "type": "mutualTLS" } }
            },
            "paths": {
                "/p": {
                    "get": {
                        "operationId": "op",
                        "security": [{ "mtls": [] }],
                        "responses": { "200": { "description": "ok" } }
                    }
                }
            }
        });
        let (_analyzed, model, sink) = runtime_plan(&document);
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        assert_eq!(
            model.operations[0].auth_plan,
            vec![vec![AuthSchemeUse {
                name: "mtls".to_owned(),
                kind: AuthKind::MutualTls,
                scopes: Vec::new(),
            }]]
        );
    }

    #[test]
    fn unknown_scheme_kind_reports_oasts1433() {
        for scheme in [
            json!({ "type": "quantum" }),
            json!({ "type": "apiKey", "in": "path", "name": "bad" }),
        ] {
            let document = json!({
                "openapi": "3.1.0",
                "components": {
                    "securitySchemes": { "weird": scheme }
                },
                "paths": {
                    "/p": {
                        "get": {
                            "operationId": "op",
                            "security": [{ "weird": [] }],
                            "responses": { "200": { "description": "ok" } }
                        }
                    }
                }
            });
            let (_analyzed, _model, sink) = runtime_plan(&document);
            let hits = sink
                .as_slice()
                .iter()
                .filter(|diagnostic| diagnostic.code == "OASTS5401")
                .collect::<Vec<_>>();
            assert_eq!(hits.len(), 1);
            assert!(hits[0].message.contains("weird"));
        }
    }

    #[test]
    fn undeclared_scheme_name_reports_oasts1434() {
        let document = json!({
            "openapi": "3.1.0",
            "components": {
                "securitySchemes": { "known": { "type": "apiKey", "in": "header", "name": "X-Key" } }
            },
            "paths": {
                "/p": {
                    "get": {
                        "operationId": "op",
                        "security": [{ "ghost": [] }],
                        "responses": { "200": { "description": "ok" } }
                    }
                }
            }
        });
        let (_analyzed, _model, sink) = runtime_plan(&document);
        let hits = sink
            .as_slice()
            .iter()
            .filter(|diagnostic| diagnostic.code == "OASTS5402")
            .collect::<Vec<_>>();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].message.contains("ghost"));
        assert!(hits[0].message.contains("op"));
    }

    #[test]
    fn auth_plan_preserves_anonymous_alternative_in_place() {
        let document = json!({
            "openapi": "3.1.0",
            "components": {
                "securitySchemes": { "k": { "type": "apiKey", "in": "query", "name": "key" } }
            },
            "paths": {
                "/p": {
                    "get": {
                        "operationId": "op",
                        "security": [{ "k": [] }, {}],
                        "responses": { "200": { "description": "ok" } }
                    }
                }
            }
        });
        let (_analyzed, model, sink) = runtime_plan(&document);
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        assert_eq!(
            model.operations[0].auth_plan,
            vec![
                vec![AuthSchemeUse {
                    name: "k".to_owned(),
                    kind: AuthKind::ApiKeyQuery {
                        name: "key".to_owned(),
                    },
                    scopes: Vec::new(),
                }],
                Vec::new(),
            ]
        );
    }

    #[test]
    fn explicit_empty_security_overrides_root_to_empty_plan() {
        let document = json!({
            "openapi": "3.1.0",
            "security": [{ "k": [] }],
            "components": {
                "securitySchemes": { "k": { "type": "apiKey", "in": "header", "name": "X-Key" } }
            },
            "paths": {
                "/p": {
                    "get": {
                        "operationId": "op",
                        "security": [],
                        "responses": { "200": { "description": "ok" } }
                    }
                }
            }
        });
        let (_analyzed, model, sink) = runtime_plan(&document);
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        assert!(model.operations[0].auth_plan.is_empty());
    }

    #[test]
    fn operation_security_overrides_root_default() {
        let document = json!({
            "openapi": "3.1.0",
            "security": [{ "rootKey": [] }],
            "components": {
                "securitySchemes": {
                    "rootKey": { "type": "apiKey", "in": "header", "name": "X-Root" },
                    "opKey": { "type": "apiKey", "in": "query", "name": "op-key" }
                }
            },
            "paths": {
                "/overridden": {
                    "get": {
                        "operationId": "overridden",
                        "security": [{ "opKey": [] }],
                        "responses": { "200": { "description": "ok" } }
                    }
                },
                "/inherits": {
                    "get": {
                        "operationId": "inherits",
                        "responses": { "200": { "description": "ok" } }
                    }
                }
            }
        });
        let (analyzed, model, sink) = runtime_plan(&document);
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        let plan_for = |id: &str| {
            let index = analyzed
                .ir
                .operations
                .iter()
                .position(|operation| operation.operation_id.as_deref() == Some(id))
                .expect("operation");
            model
                .operations
                .iter()
                .find(|plan| plan.operation_index == index)
                .expect("plan")
                .auth_plan
                .clone()
        };
        assert_eq!(
            plan_for("overridden"),
            vec![vec![AuthSchemeUse {
                name: "opKey".to_owned(),
                kind: AuthKind::ApiKeyQuery {
                    name: "op-key".to_owned(),
                },
                scopes: Vec::new(),
            }]]
        );
        assert_eq!(
            plan_for("inherits"),
            vec![vec![AuthSchemeUse {
                name: "rootKey".to_owned(),
                kind: AuthKind::ApiKeyHeader {
                    name: "X-Root".to_owned(),
                },
                scopes: Vec::new(),
            }]]
        );
    }

    #[test]
    fn oauth2_requirement_scope_outside_declared_map_warns_1440() {
        let document = json!({
            "openapi": "3.1.0",
            "components": { "securitySchemes": {
                "oauth": {
                    "type": "oauth2",
                    "flows": {
                        "implicit": {
                            "authorizationUrl": "https://example.test/authorize",
                            "scopes": { "scope.a": "A" }
                        },
                        "clientCredentials": {
                            "tokenUrl": "https://example.test/token",
                            "scopes": { "scope.b": "B" }
                        }
                    }
                }
            }},
            "paths": { "/p": { "get": {
                "operationId": "op",
                "security": [{ "oauth": ["scope.a", "scope.b", "scope.missing"] }],
                "responses": { "200": { "description": "ok" } }
            }}}
        });
        let (_analyzed, _model, sink) = runtime_plan(&document);
        let hits = sink
            .as_slice()
            .iter()
            .filter(|diagnostic| diagnostic.code == CODE_OAUTH2_REQUIREMENT_SCOPE)
            .collect::<Vec<_>>();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].severity, Severity::Warning);
        assert_eq!(hits[0].source_id.as_deref(), Some("workspace/openapi.json"));
        assert_eq!(hits[0].json_pointer.as_deref(), Some("/paths/~1p/get"));
        assert_eq!(
            hits[0].message,
            "security requirement scope 'scope.missing' is not declared by oauth2 scheme 'oauth'"
        );
    }

    #[test]
    fn oauth2_requirement_all_scopes_declared_is_clean() {
        let document = json!({
            "openapi": "3.1.0",
            "components": { "securitySchemes": {
                "oauth": {
                    "type": "oauth2",
                    "flows": {
                        "implicit": {
                            "authorizationUrl": "https://example.test/authorize",
                            "scopes": { "scope.a": "A" }
                        },
                        "clientCredentials": {
                            "tokenUrl": "https://example.test/token",
                            "scopes": { "scope.b": "B" }
                        }
                    }
                }
            }},
            "paths": { "/p": { "get": {
                "operationId": "op",
                "security": [{ "oauth": ["scope.a", "scope.b"] }],
                "responses": { "200": { "description": "ok" } }
            }}}
        });
        let diagnostics = client_diagnostics(&document);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    }

    #[test]
    fn oauth2_scheme_use_preserves_undeclared_scope() {
        let document = json!({
            "openapi": "3.1.0",
            "components": { "securitySchemes": {
                "oauth": {
                    "type": "oauth2",
                    "flows": { "clientCredentials": {
                        "tokenUrl": "https://example.test/token",
                        "scopes": { "scope.a": "A" }
                    }}
                }
            }},
            "paths": { "/p": { "get": {
                "operationId": "op",
                "security": [{ "oauth": ["scope.missing"] }],
                "responses": { "200": { "description": "ok" } }
            }}}
        });
        let (_analyzed, model, sink) = runtime_plan(&document);
        let diagnostic = sink
            .as_slice()
            .iter()
            .find(|diagnostic| diagnostic.code == CODE_OAUTH2_REQUIREMENT_SCOPE)
            .expect("undeclared scope warning");
        assert_eq!(diagnostic.severity, Severity::Warning);
        assert_eq!(
            model.operations[0].auth_plan,
            vec![vec![AuthSchemeUse {
                name: "oauth".to_owned(),
                kind: AuthKind::OAuth2,
                scopes: vec!["scope.missing".to_owned()],
            }]]
        );
    }

    #[test]
    fn oidc_requirement_scopes_unchecked() {
        let document = json!({
            "openapi": "3.1.0",
            "components": { "securitySchemes": {
                "oidc": {
                    "type": "openIdConnect",
                    "openIdConnectUrl": "https://example.test/.well-known/openid-configuration"
                }
            }},
            "paths": { "/p": { "get": {
                "operationId": "op",
                "security": [{ "oidc": ["provider-defined", "arbitrary"] }],
                "responses": { "200": { "description": "ok" } }
            }}}
        });
        let diagnostics = client_diagnostics(&document);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    }

    #[test]
    fn non_oauth_scopes_error_in_30_clean_in_31() {
        for (version, expected_code) in [
            ("3.0.3", Some(CODE_NON_OAUTH_REQUIREMENT_SCOPES)),
            ("3.1.0", None),
            ("3.2.0", None),
        ] {
            let document = json!({
                "openapi": version,
                "components": { "securitySchemes": {
                    "apiKey": { "type": "apiKey", "in": "header", "name": "X-Key" }
                }},
                "paths": { "/p": { "get": {
                    "operationId": "op",
                    "security": [{ "apiKey": ["role:reader"] }],
                    "responses": { "200": {
                        "description": "ok",
                        "content": { "application/json": { "schema": { "type": "object" } } }
                    } }
                }}}
            });
            let diagnostics = client_diagnostics(&document);
            let hits = diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.code == CODE_NON_OAUTH_REQUIREMENT_SCOPES)
                .collect::<Vec<_>>();
            match expected_code {
                Some(code) => {
                    assert_eq!(hits.len(), 1);
                    assert_eq!(hits[0].code, code);
                    assert_eq!(hits[0].severity, Severity::Error);
                    assert_eq!(hits[0].source_id.as_deref(), Some("workspace/openapi.json"));
                    assert_eq!(hits[0].json_pointer.as_deref(), Some("/paths/~1p/get"));
                    assert_eq!(
                        hits[0].message,
                        "security requirement for 'apiKey' must not list scopes in OpenAPI 3.0"
                    );
                }
                None => assert!(hits.is_empty(), "{diagnostics:#?}"),
            }
        }
    }

    #[test]
    fn media_less_30_document_still_gates_version_dependent_rules() {
        // A 3.0 document with no media anywhere (204-only response, no request/response content) has
        // no media type to infer the OAS version from. The version now rides the IR from the parser,
        // so the 3.0-only non-oauth-scopes gate (OASTS5409) still fires; the same document as 3.1 is
        // clean. (Regression: media inference defaulted a media-less document to 3.1 and silently
        // skipped the gate.)
        for (version, expected) in [("3.0.3", 1usize), ("3.1.0", 0usize), ("3.2.0", 0usize)] {
            let document = json!({
                "openapi": version,
                "components": { "securitySchemes": {
                    "apiKeyAuth": { "type": "apiKey", "in": "header", "name": "X-Key" }
                }},
                "paths": { "/p": { "get": {
                    "operationId": "op",
                    "security": [{ "apiKeyAuth": ["scopeA"] }],
                    "responses": { "204": { "description": "no content" } }
                }}}
            });
            let diagnostics = client_diagnostics(&document);
            let hits = diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.code == CODE_NON_OAUTH_REQUIREMENT_SCOPES)
                .count();
            assert_eq!(hits, expected, "version {version}: {diagnostics:#?}");
        }
    }

    #[test]
    fn a_3_2_cookie_style_parameter_selects_the_cookie_serializer_exploded_by_default() {
        let (model, sink) = parameter_model(
            "3.2.0",
            json!([
                { "name": "id", "in": "path", "required": true, "schema": { "type": "string" } },
                {
                    "name": "color",
                    "in": "cookie",
                    "style": "cookie",
                    "allowReserved": true,
                    "schema": { "type": "array", "items": { "type": "string" } }
                },
                { "name": "session", "in": "cookie", "schema": { "type": "string" } }
            ]),
        );
        assert!(sink.as_slice().is_empty(), "{:#?}", sink.as_slice());
        assert_eq!(
            model.operations[0]
                .param_plans
                .iter()
                .map(|plan| (
                    plan.resolved.style,
                    plan.resolved.explode,
                    plan.resolved.allow_reserved,
                    plan.resolved.helper
                ))
                .collect::<Vec<_>>(),
            [
                (ParamStyle::Simple, false, false, HelperId::PathSimple),
                (ParamStyle::Cookie, true, false, HelperId::CookieStyle),
                (ParamStyle::Form, true, false, HelperId::QueryForm),
            ]
        );
    }

    #[test]
    fn cookie_style_outside_in_cookie_is_an_unsupported_combination() {
        for (location, name) in [("query", "q"), ("header", "x-color"), ("path", "id")] {
            let mut parameters = vec![
                json!({ "name": "id", "in": "path", "required": true, "schema": { "type": "string" } }),
            ];
            let styled = json!({
                "name": name,
                "in": location,
                "required": true,
                "style": "cookie",
                "schema": { "type": "string" }
            });
            if location == "path" {
                parameters[0] = styled;
            } else {
                parameters.push(styled);
            }
            let (_model, sink) = parameter_model("3.2.0", Value::Array(parameters));
            assert_eq!(
                sink.as_slice()
                    .iter()
                    .map(|diagnostic| (diagnostic.code, diagnostic.severity))
                    .collect::<Vec<_>>(),
                [("OASTS5004", Severity::Error)],
                "{location}"
            );
        }
    }

    #[test]
    fn a_cookie_style_parameter_rejects_an_explicit_false_explode() {
        let (_model, sink) = parameter_model(
            "3.2.0",
            json!([
                { "name": "id", "in": "path", "required": true, "schema": { "type": "string" } },
                { "name": "color", "in": "cookie", "style": "cookie", "explode": false, "schema": { "type": "string" } }
            ]),
        );
        assert_eq!(
            sink.as_slice()
                .iter()
                .map(|diagnostic| (diagnostic.code, diagnostic.severity))
                .collect::<Vec<_>>(),
            [("OASTS5007", Severity::Error)]
        );
    }

    /// The client model for one 3.2 operation whose only parameter is a querystring with `content`, under `security`, with a query API key scheme `queryKey` sent as `api_key` and a header API key scheme `headerKey` sent as `term`.
    fn querystring_model(content: Value, security: Value) -> (ClientModel, DiagnosticSink) {
        let document = json!({
            "openapi": "3.2.0",
            "components": {
                "securitySchemes": {
                    "queryKey": { "type": "apiKey", "in": "query", "name": "api_key" },
                    "headerKey": { "type": "apiKey", "in": "header", "name": "term" }
                }
            },
            "paths": {
                "/items": {
                    "get": {
                        "operationId": "searchItems",
                        "security": security,
                        "parameters": [
                            { "name": "filter", "in": "querystring", "required": true, "content": content }
                        ],
                        "responses": { "200": { "description": "ok" } }
                    }
                }
            }
        });
        let (_temp, analyzed, config) = analyzed(
            &document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);
        (model, sink)
    }

    fn querystring_plan(model: &ClientModel) -> &QuerystringPlan {
        model.operations[0]
            .querystring_plan
            .as_ref()
            .expect("querystring plan")
    }

    fn querystring_fields(plan: &QuerystringPlan) -> Option<&[FormFieldPlan]> {
        if let QuerystringEncoding::FormUrlencoded { fields } = &plan.encoding {
            Some(fields)
        } else {
            None
        }
    }

    fn diagnostic_codes(sink: &DiagnosticSink) -> Vec<(&str, Severity)> {
        sink.as_slice()
            .iter()
            .map(|diagnostic| (diagnostic.code, diagnostic.severity))
            .collect()
    }

    #[test]
    fn a_form_querystring_plans_its_fields_with_their_encodings() {
        let (model, sink) = querystring_model(
            json!({
                "application/x-www-form-urlencoded": {
                    "schema": {
                        "type": "object",
                        "properties": {
                            "term": { "type": "string" },
                            "tags": { "type": "array", "items": { "type": "string" } }
                        }
                    },
                    "encoding": { "tags": { "explode": false } }
                }
            }),
            json!([]),
        );
        assert!(sink.as_slice().is_empty(), "{:#?}", sink.as_slice());
        let plan = querystring_plan(&model);
        assert_eq!((plan.name.as_str(), plan.required), ("filter", true));
        assert!(!plan.caller_serialized());
        let fields = querystring_fields(plan).expect("a form-urlencoded querystring");
        assert_eq!(
            fields
                .iter()
                .map(|field| match &field.serialization {
                    FieldSerializationPlan::Style { style, explode, .. } => {
                        (field.name.as_str(), Some((*style, *explode)))
                    }
                    FieldSerializationPlan::Content { .. }
                    | FieldSerializationPlan::ByValue { .. } => (field.name.as_str(), None),
                })
                .collect::<Vec<_>>(),
            [("term", None), ("tags", Some((ParamStyle::Form, false)))]
        );
    }

    #[test]
    fn a_form_querystring_is_diagnosed_as_a_form_body_is() {
        let (_model, sink) = querystring_model(
            json!({ "application/x-www-form-urlencoded": { "schema": { "type": "string" } } }),
            json!([]),
        );
        assert_eq!(
            diagnostic_codes(&sink),
            [(CODE_FORM_SCHEMA_PROPERTIES, Severity::Error)]
        );
    }

    #[test]
    fn querystring_media_selects_its_encoding() {
        for (content, expected) in [
            (
                json!({ "application/json": { "schema": { "type": "object" } } }),
                QuerystringEncoding::Json,
            ),
            (
                json!({ "application/problem+json": { "schema": { "type": "array" } } }),
                QuerystringEncoding::Json,
            ),
            (
                json!({ "text/plain": { "schema": { "type": "string" } } }),
                QuerystringEncoding::Text,
            ),
        ] {
            let (model, sink) = querystring_model(content.clone(), json!([]));
            assert!(
                sink.as_slice().is_empty(),
                "{content}: {:#?}",
                sink.as_slice()
            );
            assert_eq!(querystring_plan(&model).encoding, expected, "{content}");
            assert!(
                querystring_fields(querystring_plan(&model)).is_none(),
                "{content}"
            );
        }
    }

    #[test]
    fn a_querystring_the_client_cannot_serialize_is_caller_serialized_with_a_warning() {
        for content in [
            json!({ "application/jsonpath": { "schema": { "type": "string" } } }),
            json!({ "text/plain": { "schema": { "type": "integer" } } }),
        ] {
            let (model, sink) = querystring_model(content.clone(), json!([]));
            assert_eq!(
                diagnostic_codes(&sink),
                [(CODE_CONTENT_CALLER_SERIALIZED, Severity::Warning)],
                "{content}"
            );
            assert!(querystring_plan(&model).caller_serialized(), "{content}");
        }
    }

    #[test]
    fn a_cookie_parameter_named_like_a_property_of_an_exploded_cookie_object_collides() {
        let collisions = |parameters: Value| {
            let document = json!({
                "openapi": "3.2.0",
                "components": {
                    "schemas": {
                        "Theme": { "type": "object", "properties": { "theme": { "type": "string" } } },
                        "Prefs": {
                            "allOf": [
                                { "type": "object", "properties": { "R": { "type": "integer" } } },
                                { "$ref": "#/components/schemas/Theme" }
                            ]
                        },
                        "Spaced": { "type": "object", "properties": { "a%20b": { "type": "string" } } },
                        "Either": {
                            "oneOf": [
                                { "type": "object", "properties": { "color": { "type": "string" } } },
                                { "type": "object", "properties": { "R": { "type": "integer" } } }
                            ]
                        }
                    }
                },
                "paths": {
                    "/preferences": {
                        "get": {
                            "operationId": "getPreferences",
                            "parameters": parameters,
                            "responses": { "204": { "description": "ok" } }
                        }
                    }
                }
            });
            let (_temp, analyzed, config) = analyzed(
                &document,
                json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
            );
            let mut sink = DiagnosticSink::new();
            let model = build_client_model(&analyzed, &config, &mut sink);
            assert_eq!(model.operations.len(), 1);
            sink.as_slice()
                .iter()
                .filter(|diagnostic| diagnostic.code == "OASTS5003")
                .map(|diagnostic| {
                    (
                        diagnostic.message.clone(),
                        diagnostic.severity,
                        diagnostic.json_pointer.as_deref().map(str::to_owned),
                    )
                })
                .collect::<Vec<_>>()
        };
        let object = |style: &str, schema: &str| {
            json!({
                "name": "prefs",
                "in": "cookie",
                "style": style,
                "schema": { "$ref": format!("#/components/schemas/{schema}") }
            })
        };
        let cookie = |name: &str, style: &str| json!({ "name": name, "in": "cookie", "style": style, "schema": { "type": "string" } });
        // A property reached through `allOf` and `$ref` collides with a cookie parameter of any style.
        for style in ["cookie", "form"] {
            assert_eq!(
                collisions(json!([object("cookie", "Prefs"), cookie("theme", style)])),
                [(
                    "cookie parameter 'theme' collides with property 'theme' of cookie parameter 'prefs' at the same wire key".to_owned(),
                    Severity::Error,
                    Some("/paths/~1preferences/get/parameters/0".to_owned())
                )],
                "{style}"
            );
        }
        // A property one `oneOf` branch declares is sent whenever that branch's value is.
        assert_eq!(
            collisions(json!([object("cookie", "Either"), cookie("color", "cookie")])),
            [(
                "cookie parameter 'color' collides with property 'color' of cookie parameter 'prefs' at the same wire key".to_owned(),
                Severity::Error,
                Some("/paths/~1preferences/get/parameters/0".to_owned())
            )]
        );
        // A form cookie is sent under its percent-encoded name, which a property can spell out.
        assert_eq!(
            collisions(json!([object("cookie", "Spaced"), cookie("a b", "form")])),
            [(
                "cookie parameter 'a b' collides with property 'a%20b' of cookie parameter 'prefs' at the same wire key".to_owned(),
                Severity::Error,
                Some("/paths/~1preferences/get/parameters/0".to_owned())
            )]
        );
        assert_eq!(
            collisions(json!([object("cookie", "Spaced"), cookie("a c", "form")])),
            []
        );
        // A form cookie sends the whole object under its own name, and a query parameter shares no wire key with a cookie.
        assert_eq!(
            collisions(json!([object("form", "Prefs"), cookie("theme", "cookie")])),
            []
        );
        assert_eq!(
            collisions(json!([
                object("cookie", "Prefs"),
                { "name": "theme", "in": "query", "schema": { "type": "string" } }
            ])),
            []
        );
    }

    #[test]
    fn a_cookie_api_key_named_like_a_property_of_an_exploded_cookie_object_collides() {
        let collisions = |parameter: Value, security: Value| {
            let document = json!({
                "openapi": "3.2.0",
                "components": {
                    "securitySchemes": {
                        "cookieKey": { "type": "apiKey", "in": "cookie", "name": "sid" },
                        "headerKey": { "type": "apiKey", "in": "header", "name": "sid" }
                    },
                    "schemas": {
                        "Session": { "type": "object", "properties": { "sid": { "type": "string" } } },
                        "Rgb": {
                            "allOf": [
                                { "type": "object", "properties": { "R": { "type": "integer" } } },
                                { "$ref": "#/components/schemas/Session" }
                            ]
                        }
                    }
                },
                "paths": {
                    "/preferences": {
                        "get": {
                            "operationId": "getPreferences",
                            "security": security,
                            "parameters": [parameter],
                            "responses": { "204": { "description": "ok" } }
                        }
                    }
                }
            });
            let (_temp, analyzed, config) = analyzed(
                &document,
                json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
            );
            let mut sink = DiagnosticSink::new();
            let model = build_client_model(&analyzed, &config, &mut sink);
            assert_eq!(model.operations.len(), 1);
            sink.as_slice()
                .iter()
                .filter(|diagnostic| diagnostic.code == "OASTS5003")
                .map(|diagnostic| (diagnostic.message.clone(), diagnostic.severity))
                .collect::<Vec<_>>()
        };
        let object = |style: &str| {
            json!({
                "name": "rgb",
                "in": "cookie",
                "style": style,
                "schema": { "$ref": "#/components/schemas/Rgb" }
            })
        };
        assert_eq!(
            collisions(object("cookie"), json!([{ "cookieKey": [] }])),
            [(
                "security scheme 'cookieKey' collides with property 'sid' of cookie parameter 'rgb' at the same wire key".to_owned(),
                Severity::Error
            )]
        );
        // A form cookie sends the whole object under its own name, and a header key shares no wire key with a cookie.
        assert_eq!(collisions(object("form"), json!([{ "cookieKey": [] }])), []);
        assert_eq!(
            collisions(object("cookie"), json!([{ "headerKey": [] }])),
            []
        );
        // An exploded array repeats its own name and declares no property names.
        assert_eq!(
            collisions(
                json!({
                    "name": "color",
                    "in": "cookie",
                    "style": "cookie",
                    "schema": { "type": "array", "items": { "type": "string" } }
                }),
                json!([{ "cookieKey": [] }])
            ),
            []
        );
    }

    #[test]
    fn a_query_api_key_named_like_a_form_querystring_field_collides() {
        let form = |field: &str| {
            json!({
                "application/x-www-form-urlencoded": {
                    "schema": { "type": "object", "properties": { field: { "type": "string" } } }
                }
            })
        };
        let (_model, sink) = querystring_model(form("api_key"), json!([{ "queryKey": [] }]));
        assert_eq!(diagnostic_codes(&sink), [("OASTS5003", Severity::Error)]);
        let (_model, sink) = querystring_model(form("term"), json!([{ "queryKey": [] }]));
        assert!(sink.as_slice().is_empty(), "{:#?}", sink.as_slice());
        // A header API key never shares a wire key with a query field, whatever it is named.
        let (_model, sink) = querystring_model(form("term"), json!([{ "headerKey": [] }]));
        assert!(sink.as_slice().is_empty(), "{:#?}", sink.as_slice());
        // A JSON querystring names no fields statically, and a query key appended to it leaves a query string that is no longer JSON.
        let (_model, sink) = querystring_model(
            json!({ "application/json": { "schema": { "type": "object", "properties": { "api_key": {} } } } }),
            json!([{ "queryKey": [] }]),
        );
        assert_eq!(
            diagnostic_codes(&sink),
            [(CODE_QUERY_KEY_AFTER_QUERYSTRING, Severity::Warning)]
        );
        let (_model, sink) = querystring_model(
            json!({ "text/plain": { "schema": { "type": "string" } } }),
            json!([{ "headerKey": [] }]),
        );
        assert!(sink.as_slice().is_empty(), "{:#?}", sink.as_slice());
    }

    type BodiesById = std::collections::BTreeMap<String, Option<BodyPlan>>;
    /// A diagnostic as (code, severity, pointer, message).
    type ReportedDiagnostic = (String, Severity, String, String);

    /// The body plan of every operation of a document, by `operationId`, and the client model's diagnostics.
    fn positional_bodies(document: &Value) -> (BodiesById, Vec<ReportedDiagnostic>) {
        let (_temp, analyzed, config, parse) = analyzed_with_diagnostics(
            document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        assert!(!parse.has_errors(), "{:#?}", parse.as_slice());
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);
        let bodies = model
            .operations
            .iter()
            .map(|plan| {
                (
                    analyzed.ir.operations[plan.operation_index]
                        .operation_id
                        .clone()
                        .unwrap_or_default(),
                    plan.body_plan.clone(),
                )
            })
            .collect();
        let diagnostics = sink
            .as_slice()
            .iter()
            .map(|diagnostic| {
                (
                    diagnostic.code.to_owned(),
                    diagnostic.severity,
                    diagnostic
                        .json_pointer
                        .as_deref()
                        .unwrap_or_default()
                        .to_owned(),
                    diagnostic.message.clone(),
                )
            })
            .collect();
        (bodies, diagnostics)
    }

    /// What a positional slot sends: whether it is required, its admitted media, their payload kinds, whether it is an upload, its wrapper, and its part headers.
    type SlotSummary = (
        bool,
        Vec<String>,
        Vec<PayloadKind>,
        bool,
        FieldWrapperPlan,
        Vec<(String, bool)>,
    );

    fn slot_summary(part: &PositionalPartPlan) -> SlotSummary {
        assert_eq!(part.naming, PartNaming::Unnamed);
        assert_eq!(part.value.position, PartPosition::ByPosition);
        let media = part
            .value
            .serialization
            .content_media()
            .expect("a positional part is content-serialized");
        (
            part.value.required,
            media.values.clone(),
            media.payloads.clone(),
            media.binary_upload,
            part.value.wrapper,
            part.headers
                .iter()
                .map(|header| (header.name.clone(), header.required))
                .collect(),
        )
    }

    impl BodyPlan {
        fn positional_parts(&self) -> Option<(&str, &PositionalPartsPlan)> {
            if let Self::PositionalMultipart { media, parts, .. } = self {
                Some((media, parts))
            } else {
                None
            }
        }
    }

    fn positional_summary(
        plan: Option<&BodyPlan>,
    ) -> (String, Vec<SlotSummary>, Option<SlotSummary>, usize) {
        let (media, parts) = plan
            .and_then(BodyPlan::positional_parts)
            .expect("a body encoded by position");
        (
            media.to_owned(),
            parts.prefix.iter().map(slot_summary).collect(),
            parts.rest.as_ref().map(slot_summary),
            parts.required,
        )
    }

    fn wrapper(wrapped: bool, content_type_literal: bool) -> FieldWrapperPlan {
        FieldWrapperPlan {
            wrapped,
            content_type_literal,
            filename: false,
        }
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    fn operation_document(operations: &[(&str, Value)]) -> Value {
        let paths = operations
            .iter()
            .map(|(id, content)| {
                (
                    format!("/{id}"),
                    json!({ "post": {
                        "operationId": id,
                        "requestBody": { "required": true, "content": content },
                        "responses": { "204": { "description": "ok" } }
                    } }),
                )
            })
            .collect::<serde_json::Map<_, _>>();
        json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "paths": paths
        })
    }

    #[test]
    fn an_ordered_unnamed_multipart_body_is_encoded_by_position() {
        // OAS 3.2 §4.15.4.6: a JSON metadata part, then an image part whose empty schema `image/*` makes an upload.
        let document = operation_document(&[(
            "uploadDocument",
            json!({ "multipart/mixed": {
                "schema": {
                    "type": "array",
                    "prefixItems": [
                        { "type": "object", "properties": {
                            "author": { "type": "string" },
                            "created": { "type": "string", "format": "datetime" },
                            "copyright": { "type": "string" },
                            "license": { "type": "string" }
                        } },
                        {}
                    ]
                },
                "prefixEncoding": [{}, { "contentType": "image/*" }]
            } }),
        )]);
        let (bodies, diagnostics) = positional_bodies(&document);
        assert_eq!(
            positional_summary(bodies["uploadDocument"].as_ref()),
            (
                "multipart/mixed".to_owned(),
                vec![
                    (
                        true,
                        strings(&["application/json"]),
                        vec![PayloadKind::Json],
                        false,
                        wrapper(false, true),
                        vec![],
                    ),
                    (
                        true,
                        strings(&["image/*"]),
                        vec![PayloadKind::Binary],
                        true,
                        wrapper(true, false),
                        vec![],
                    ),
                ],
                None,
                2,
            )
        );
        // An array schema names no form fields, and a body encoded by position is not diagnosed as one.
        assert_eq!(diagnostics, vec![]);
    }

    #[test]
    fn an_ordered_multipart_body_sends_its_declared_part_headers() {
        // OAS 3.2 §4.15.4.7: the root HTML part and every later resource carry a required Content-Location, and Content-ID is forbidden by `schema: false`. The key quotes its `type` value, which RFC 9110 requires for a value containing `/`.
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "components": {
                "headers": {
                    "RFC2557NoContentId": {
                        "description": "Use Content-Location instead of Content-ID",
                        "schema": false
                    },
                    "RFC2557ContentLocation": {
                        "required": true,
                        "schema": {
                            "$comment": "Use a full URI (not a relative reference)",
                            "type": "string",
                            "format": "uri"
                        }
                    }
                },
                "requestBodies": {
                    "RFC2557": { "content": { "multipart/related; type=\"text/html\"": {
                        "schema": {
                            "prefixItems": [{ "type": "string" }],
                            "items": { "anyOf": [
                                { "type": "string" },
                                { "$comment": "To allow binary, this must always pass" }
                            ] }
                        },
                        "prefixEncoding": [{
                            "contentType": "text/html",
                            "headers": {
                                "Content-ID": { "$ref": "#/components/headers/RFC2557NoContentId" },
                                "Content-Location": { "$ref": "#/components/headers/RFC2557ContentLocation" }
                            }
                        }],
                        "itemEncoding": {
                            "contentType": "text/css,text/javascript,image/*",
                            "headers": {
                                "Content-ID": { "$ref": "#/components/headers/RFC2557NoContentId" },
                                "Content-Location": { "$ref": "#/components/headers/RFC2557ContentLocation" }
                            }
                        }
                    } } }
                }
            },
            "paths": { "/pages": { "post": {
                "operationId": "publishPage",
                "requestBody": { "$ref": "#/components/requestBodies/RFC2557" },
                "responses": { "204": { "description": "ok" } }
            } } }
        });
        let (bodies, diagnostics) = positional_bodies(&document);
        let location = || vec![("Content-Location".to_owned(), true)];
        assert_eq!(
            positional_summary(bodies["publishPage"].as_ref()),
            (
                "multipart/related;type=\"text/html\"".to_owned(),
                vec![(
                    true,
                    strings(&["text/html"]),
                    vec![PayloadKind::Text],
                    false,
                    wrapper(false, true),
                    location(),
                )],
                // The rest admits every value and its media list mixes text with images, so the image range alone takes bytes, and the part as a whole is not an upload.
                Some((
                    false,
                    strings(&["text/css", "text/javascript", "image/*"]),
                    vec![PayloadKind::Text, PayloadKind::Text, PayloadKind::Binary],
                    false,
                    wrapper(true, false),
                    location(),
                )),
                1,
            )
        );
        // A forbidden header is left out silently.
        assert_eq!(diagnostics, vec![]);
    }

    /// The `(values, payloads, binary_upload, filename)` a part's value is planned with.
    fn part_media_summary(field: &FormFieldPlan) -> (Vec<String>, Vec<PayloadKind>, bool, bool) {
        let media = field
            .serialization
            .content_media()
            .expect("a content-serialized part");
        (
            media.values.clone(),
            media.payloads.clone(),
            media.binary_upload,
            field.wrapper.filename,
        )
    }

    #[test]
    fn a_part_mixing_text_and_byte_media_takes_a_payload_per_media_where_it_is_ordered_by_position()
    {
        let mixed = || json!({ "contentType": "text/plain, image/png" });
        let document = operation_document(&[
            (
                "unnamed",
                json!({ "multipart/mixed": {
                    "schema": { "type": "array", "prefixItems": [
                        {},
                        { "type": "string" },
                        { "contentEncoding": "base64" },
                        { "format": "byte" },
                        {}
                    ] },
                    "prefixEncoding": [
                        mixed(),
                        mixed(),
                        mixed(),
                        mixed(),
                        { "contentType": "application/json, image/*, text/*" }
                    ]
                } }),
            ),
            (
                "form",
                json!({ "multipart/form-data": {
                    "schema": { "type": "array", "prefixItems": [
                        { "type": "object", "properties": { "file": {} } }
                    ], "items": {} },
                    "prefixEncoding": [mixed()],
                    "itemEncoding": { "contentType": "image/png, text/plain" }
                } }),
            ),
            (
                "nested",
                json!({ "multipart/mixed": {
                    "schema": { "type": "array", "prefixItems": [
                        { "type": "array", "prefixItems": [{}] },
                        { "type": "object", "properties": { "inner": {} } }
                    ] },
                    "prefixEncoding": [
                        { "contentType": "multipart/mixed", "prefixEncoding": [mixed()] },
                        { "contentType": "multipart/form-data", "encoding": { "inner": mixed() } }
                    ]
                } }),
            ),
        ]);
        let (bodies, diagnostics) = positional_bodies(&document);
        let parts = |id: &str| -> PositionalPartsPlan {
            bodies[id]
                .as_ref()
                .and_then(BodyPlan::positional_parts)
                .expect("a body encoded by position")
                .1
                .clone()
        };
        let text_and_png = |payloads: [PayloadKind; 2], filename: bool| {
            (
                strings(&["text/plain", "image/png"]),
                payloads.to_vec(),
                false,
                filename,
            )
        };
        let unnamed = parts("unnamed");
        assert_eq!(
            unnamed
                .prefix
                .iter()
                .map(|part| part_media_summary(&part.value))
                .collect::<Vec<_>>(),
            vec![
                // An unconstrained part sends bytes for the byte-only media alone, and an unnamed part carries no filename.
                text_and_png([PayloadKind::Text, PayloadKind::Binary], false),
                // A string, a contentEncoding and a typeless `format: byte` each constrain the part to text.
                text_and_png([PayloadKind::Text, PayloadKind::Text], false),
                text_and_png([PayloadKind::Text, PayloadKind::Text], false),
                text_and_png([PayloadKind::Text, PayloadKind::Text], false),
                // A range takes bytes when it can match only byte media, and a textual range keeps its payload.
                (
                    strings(&["application/json", "image/*", "text/*"]),
                    vec![PayloadKind::Json, PayloadKind::Binary, PayloadKind::Text],
                    false,
                    false,
                ),
            ]
        );
        // A part of array-modelled form data carries a Content-Disposition, so an upload under a byte media can carry a filename.
        let form = parts("form");
        assert_eq!(
            part_media_summary(&form.prefix[0].value),
            text_and_png([PayloadKind::Text, PayloadKind::Binary], true)
        );
        assert_eq!(
            part_media_summary(&form.rest.as_ref().expect("an open rest").value),
            (
                strings(&["image/png", "text/plain"]),
                vec![PayloadKind::Binary, PayloadKind::Text],
                false,
                true,
            )
        );
        // A nested part takes the same rule, by position and, under nested form data, by name.
        let nested = parts("nested");
        assert!(
            matches!(
                &nested.prefix[0].value.nested,
                Some(NestedPartsPlan::Positional(inner))
                    if part_media_summary(&inner.prefix[0].value)
                        == text_and_png([PayloadKind::Text, PayloadKind::Binary], false)
            ),
            "{nested:#?}"
        );
        assert!(
            matches!(
                &nested.prefix[1].value.nested,
                Some(NestedPartsPlan::Named(fields))
                    if part_media_summary(&fields[0])
                        == text_and_png([PayloadKind::Text, PayloadKind::Binary], true)
            ),
            "{nested:#?}"
        );
        assert_eq!(diagnostics, vec![]);
    }

    #[test]
    fn a_part_mixing_text_and_byte_media_stays_text_by_name() {
        // A `multipart/form-data` body encoded by name keeps one payload for every media its list admits, in every version.
        for version in ["3.0.3", "3.1.1", "3.2.0"] {
            let (model, _) = cyclic_composition_model(
                version,
                form_data_operation(
                    json!({}),
                    json!({ "p": { "contentType": "text/plain, image/png" } }),
                ),
            );
            assert_eq!(
                field_p_media(&model),
                (
                    strings(&["text/plain", "image/png"]),
                    vec![PayloadKind::Text, PayloadKind::Text],
                    false
                ),
                "{version}"
            );
            let fields = model.operations[0]
                .body_plan
                .as_ref()
                .and_then(BodyPlan::multipart_fields)
                .expect("multipart body");
            assert!(!fields[0].wrapper.filename, "{version}");
            assert!(!fields[0].admits_upload(), "{version}");
        }
    }

    #[test]
    fn a_multipart_body_is_encoded_by_position_only_where_oasts_frames_it() {
        let array = || json!({ "type": "array", "items": { "type": "string" } });
        let document = operation_document(&[
            (
                "streamed",
                json!({ "multipart/mixed": { "schema": array(), "x-oasts-streaming": true } }),
            ),
            (
                "anyMultipart",
                json!({ "multipart/*": { "schema": array() } }),
            ),
            (
                "itemSchema",
                json!({ "multipart/mixed": { "schema": array(), "itemSchema": { "type": "string" } } }),
            ),
            (
                "unconstrained",
                json!({ "multipart/mixed": { "schema": {} } }),
            ),
            (
                "positional",
                json!({ "multipart/mixed": { "schema": array() } }),
            ),
        ]);
        let (bodies, diagnostics) = positional_bodies(&document);
        assert!(
            matches!(
                bodies["streamed"],
                Some(BodyPlan::TopLevelStream { items: None, .. })
            ),
            "{:#?}",
            bodies["streamed"]
        );
        let any_arm = bodies["anyMultipart"]
            .as_ref()
            .and_then(BodyPlan::discriminated_arms)
            .map(|(arms, _)| arms[0].plan.clone());
        assert!(
            matches!(any_arm, Some(BodyPlan::TopLevelBinary { .. })),
            "{any_arm:#?}"
        );
        // A stream of parts: its one slot is the item schema's, a string sent as text.
        assert!(
            matches!(
                &bodies["itemSchema"],
                Some(BodyPlan::MultipartSequence { media, part, .. })
                    if media == "multipart/mixed"
                        && part.naming == PartNaming::Unnamed
                        && matches!(part.value.schema, SchemaNode::Primitive { ty: PrimitiveType::String, .. })
                        && !part.value.admits_upload()
            ),
            "{:#?}",
            bodies["itemSchema"]
        );
        assert!(
            matches!(
                bodies["unconstrained"],
                Some(BodyPlan::TopLevelBinary { .. })
            ),
            "{:#?}",
            bodies["unconstrained"]
        );
        assert_eq!(
            bodies["unconstrained"]
                .as_ref()
                .and_then(BodyPlan::positional_parts),
            None
        );
        assert_eq!(
            positional_summary(bodies["positional"].as_ref()).3,
            0,
            "an items-only array has no required slot"
        );
        // The media types that are not encoded by position keep the by-name diagnostics they had, so an array schema is still refused there; a stream of parts is not read by name, so its item schema is not.
        let refused = diagnostics
            .iter()
            .filter(|(code, ..)| code == CODE_FORM_SCHEMA_PROPERTIES)
            .map(|(_, _, pointer, _)| pointer.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            refused,
            vec![
                "/paths/~1streamed/post/requestBody/content/multipart~1mixed",
                "/paths/~1anyMultipart/post/requestBody/content/multipart~1*",
            ]
        );
    }

    #[test]
    fn a_multipart_body_before_3_2_is_not_encoded_by_position() {
        let mut document = operation_document(&[(
            "upload",
            json!({ "multipart/mixed": { "schema": { "type": "array", "items": { "type": "string" } } } }),
        )]);
        document["openapi"] = json!("3.1.0");
        let (bodies, diagnostics) = positional_bodies(&document);
        assert!(
            matches!(bodies["upload"], Some(BodyPlan::TopLevelBinary { .. })),
            "{:#?}",
            bodies["upload"]
        );
        assert_eq!(
            diagnostics
                .iter()
                .map(|(code, severity, ..)| (code.as_str(), *severity))
                .collect::<Vec<_>>(),
            vec![(CODE_FORM_SCHEMA_PROPERTIES, Severity::Error)]
        );
    }

    #[test]
    fn positional_slots_follow_prefix_items_then_the_rest() {
        let string = || json!({ "type": "string" });
        let document = operation_document(&[
            // `prefixEncoding` past an empty prefix adds optional slots of the item schema.
            (
                "itemsOnly",
                json!({ "multipart/mixed": {
                    "schema": { "type": "array", "items": string() },
                    "prefixEncoding": [{ "contentType": "text/csv" }, {}],
                    "itemEncoding": { "contentType": "text/markdown" }
                } }),
            ),
            // An unconstrained rest is extended by `prefixEncoding` but has no slot of its own without `itemEncoding`.
            (
                "openTail",
                json!({ "multipart/mixed": {
                    "schema": { "type": "array", "prefixItems": [string()] },
                    "prefixEncoding": [{}, { "contentType": "image/png" }]
                } }),
            ),
            // `items: false` admits nothing past the prefix, so later Encoding Objects describe no part.
            (
                "closedTail",
                json!({ "multipart/mixed": {
                    "schema": { "type": "array", "prefixItems": [string()], "items": false },
                    "prefixEncoding": [{}, { "contentType": "image/png" }],
                    "itemEncoding": { "contentType": "image/png" }
                } }),
            ),
            // `items: false` with no `prefixItems` admits only an empty array.
            (
                "noItems",
                json!({ "multipart/mixed": {
                    "schema": { "type": "array", "items": false },
                    "prefixEncoding": [{}],
                    "itemEncoding": {}
                } }),
            ),
            // A prefix slot past `prefixEncoding` takes `itemEncoding`, and an unconstrained rest described by it is a slot.
            (
                "itemTail",
                json!({ "multipart/mixed": {
                    "schema": { "type": "array", "prefixItems": [string(), { "type": "integer" }], "items": true },
                    "prefixEncoding": [{ "contentType": "text/csv" }],
                    "itemEncoding": { "contentType": "application/json" }
                } }),
            ),
        ]);
        let (bodies, diagnostics) = positional_bodies(&document);
        // Only the body admitting no part is reported.
        assert_eq!(
            diagnostics
                .iter()
                .map(|(code, _, pointer, _)| (code.as_str(), pointer.as_str()))
                .collect::<Vec<_>>(),
            [(
                CODE_MULTIPART_BODY_UNSENDABLE,
                "/paths/~1noItems/post/requestBody/content/multipart~1mixed"
            )]
        );
        let slots = |id: &str| {
            let (_, prefix, rest, required) = positional_summary(bodies[id].as_ref());
            let brief = |slot: SlotSummary| (slot.0, slot.1, slot.2);
            (
                prefix.into_iter().map(brief).collect::<Vec<_>>(),
                rest.map(brief),
                required,
            )
        };
        assert_eq!(
            slots("itemsOnly"),
            (
                vec![
                    (false, strings(&["text/csv"]), vec![PayloadKind::Text]),
                    (false, strings(&["text/plain"]), vec![PayloadKind::Text]),
                ],
                Some((false, strings(&["text/markdown"]), vec![PayloadKind::Text])),
                0,
            )
        );
        assert_eq!(
            slots("openTail"),
            (
                vec![
                    (true, strings(&["text/plain"]), vec![PayloadKind::Text]),
                    (false, strings(&["image/png"]), vec![PayloadKind::Binary]),
                ],
                None,
                1,
            )
        );
        assert_eq!(
            slots("closedTail"),
            (
                vec![(true, strings(&["text/plain"]), vec![PayloadKind::Text])],
                None,
                1,
            )
        );
        assert_eq!(slots("noItems"), (vec![], None, 0));
        assert_eq!(
            slots("itemTail"),
            (
                vec![
                    (true, strings(&["text/csv"]), vec![PayloadKind::Text]),
                    (
                        true,
                        strings(&["application/json"]),
                        vec![PayloadKind::Json]
                    ),
                ],
                Some((
                    false,
                    strings(&["application/json"]),
                    vec![PayloadKind::Json]
                )),
                2,
            )
        );
    }

    #[test]
    fn a_positional_part_header_that_cannot_be_sent_is_reported() {
        let string = || json!({ "schema": { "type": "string" } });
        let document = operation_document(&[
            (
                "headers",
                json!({ "multipart/mixed": {
                    "schema": { "type": "array", "prefixItems": [{ "type": "string" }] },
                    "prefixEncoding": [{ "headers": {
                        "Content-Type": string(),
                        "X-Gone": { "schema": false },
                        "Bad Name": string(),
                        "X-Body": { "content": { "application/json": { "schema": { "type": "string" } } } },
                        "X-Trace": { "required": true, "schema": { "type": "string" } },
                        "x-trace": string(),
                        "X-Meta": { "schema": { "type": "object" } },
                        "X-List": { "schema": { "type": "array", "items": { "type": "string" } } },
                        "Content-Transfer-Encoding": { "schema": { "type": "string", "enum": ["8bit", "base64"] } },
                        "X-Count": { "schema": { "type": "integer" } }
                    } }]
                } }),
            ),
            // One `itemEncoding` describing three slots is reported once.
            (
                "shared",
                json!({ "multipart/mixed": {
                    "schema": { "type": "array", "prefixItems": [{ "type": "string" }, { "type": "string" }], "items": { "type": "string" } },
                    "itemEncoding": { "headers": { "Bad Name": string() } }
                } }),
            ),
        ]);
        let (bodies, diagnostics) = positional_bodies(&document);
        let (_, prefix, _, _) = positional_summary(bodies["headers"].as_ref());
        assert_eq!(
            prefix[0].5,
            vec![("X-Trace".to_owned(), true), ("X-Count".to_owned(), false)]
        );
        let header = |op: &str, encoding: &str, name: &str| {
            format!(
                "/paths/~1{op}/post/requestBody/content/multipart~1mixed/{encoding}/headers/{name}"
            )
        };
        let reported = |op: &str, encoding: &str, name: &str, reason: &str| {
            (
                CODE_PART_HEADER_NEVER_EMITTED.to_owned(),
                Severity::Warning,
                header(op, encoding, name),
                format!("multipart part header '{name}' is never emitted: {reason}"),
            )
        };
        assert_eq!(
            diagnostics,
            vec![
                reported(
                    "headers",
                    "prefixEncoding/0",
                    "Bad Name",
                    "its name is not an HTTP field name token (RFC 9110 §5.6.2)"
                ),
                reported(
                    "headers",
                    "prefixEncoding/0",
                    "X-Body",
                    "it is declared with content, and a part header is sent only from a schema"
                ),
                reported(
                    "headers",
                    "prefixEncoding/0",
                    "x-trace",
                    "an earlier header of this part has the same name ignoring case"
                ),
                reported(
                    "headers",
                    "prefixEncoding/0",
                    "X-Meta",
                    "its schema admits an object or an array, which a header value cannot carry"
                ),
                reported(
                    "headers",
                    "prefixEncoding/0",
                    "X-List",
                    "its schema admits an object or an array, which a header value cannot carry"
                ),
                reported(
                    "headers",
                    "prefixEncoding/0",
                    "Content-Transfer-Encoding",
                    "it admits a Content-Transfer-Encoding other than 7bit, 8bit or binary"
                ),
                reported(
                    "shared",
                    "itemEncoding",
                    "Bad Name",
                    "its name is not an HTTP field name token (RFC 9110 §5.6.2)"
                ),
            ]
        );
    }

    #[test]
    fn positional_encodings_on_a_body_not_encoded_by_position_are_reported_as_ignored() {
        let array = || json!({ "type": "array", "items": { "type": "string" } });
        let object = || json!({ "type": "object", "properties": { "note": { "type": "string" } } });
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "components": { "schemas": { "List": array() } },
            "paths": {}
        });
        let mut document = document;
        let operations = operation_document(&[
            (
                "raw",
                json!({ "multipart/mixed": { "prefixEncoding": [{}] } }),
            ),
            (
                "object",
                json!({ "multipart/mixed": { "schema": object(), "itemEncoding": {} } }),
            ),
            (
                "composed",
                json!({ "multipart/mixed": {
                    "schema": { "$ref": "#/components/schemas/List", "prefixItems": [{ "type": "string" }] },
                    "prefixEncoding": [{}]
                } }),
            ),
            (
                "formObject",
                json!({ "multipart/form-data": { "schema": object(), "prefixEncoding": [{}], "itemEncoding": {} } }),
            ),
            // Array-modelled form data and a body encoded by position use them.
            (
                "formArray",
                json!({ "multipart/form-data": { "schema": array(), "prefixEncoding": [{}] } }),
            ),
            (
                "positional",
                json!({ "multipart/mixed": { "schema": array(), "prefixEncoding": [{}] } }),
            ),
            (
                "formAny",
                json!({ "multipart/form-data": { "prefixEncoding": [{}] } }),
            ),
            (
                "streamed",
                json!({ "multipart/mixed": { "schema": array(), "x-oasts-streaming": true, "prefixEncoding": [{}] } }),
            ),
            // Streaming is reported before the missing schema of form data.
            (
                "streamedForm",
                json!({ "multipart/form-data": { "x-oasts-streaming": true, "itemEncoding": {} } }),
            ),
            // A range is reported before streaming and whatever its schema is.
            (
                "anyMultipart",
                json!({ "multipart/*": { "schema": array(), "x-oasts-streaming": true, "prefixEncoding": [{}] } }),
            ),
            // A range keeps its itemSchema ignored, so the range is what is reported.
            (
                "anyItemSchema",
                json!({ "multipart/*": { "schema": array(), "itemSchema": { "type": "string" }, "itemEncoding": {} } }),
            ),
        ]);
        document["paths"] = operations["paths"].clone();
        let (_, diagnostics) = positional_bodies(&document);
        let ignored = diagnostics
            .iter()
            .filter(|(code, ..)| code == CODE_POSITIONAL_ENCODING_IGNORED)
            .map(|(_, severity, pointer, message)| (*severity, pointer.as_str(), message.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(
            ignored,
            vec![
                (
                    Severity::Warning,
                    "/paths/~1raw/post/requestBody/content/multipart~1mixed",
                    "prefixEncoding on request body media 'multipart/mixed' is ignored: the body has no array schema, so it is sent as the caller's raw bytes",
                ),
                (
                    Severity::Warning,
                    "/paths/~1object/post/requestBody/content/multipart~1mixed",
                    "itemEncoding on request body media 'multipart/mixed' is ignored: the body schema is not an array schema, so the body is not encoded by position",
                ),
                (
                    Severity::Warning,
                    "/paths/~1composed/post/requestBody/content/multipart~1mixed",
                    "prefixEncoding on request body media 'multipart/mixed' is ignored: the body schema is an array only through allOf, oneOf or anyOf, which encoding by position does not resolve",
                ),
                (
                    Severity::Warning,
                    "/paths/~1formObject/post/requestBody/content/multipart~1form-data",
                    "prefixEncoding and itemEncoding on request body media 'multipart/form-data' are ignored: the body schema is not an array schema, so the body is not encoded by position",
                ),
                (
                    Severity::Warning,
                    "/paths/~1formAny/post/requestBody/content/multipart~1form-data",
                    "prefixEncoding on request body media 'multipart/form-data' is ignored: the body has no array schema, so it is encoded by name, not by position",
                ),
                (
                    Severity::Warning,
                    "/paths/~1streamed/post/requestBody/content/multipart~1mixed",
                    "prefixEncoding on request body media 'multipart/mixed' is ignored: the body is marked x-oasts-streaming, so it is sent as the caller's byte stream, not encoded by position",
                ),
                (
                    Severity::Warning,
                    "/paths/~1streamedForm/post/requestBody/content/multipart~1form-data",
                    "itemEncoding on request body media 'multipart/form-data' is ignored: the body is marked x-oasts-streaming, so it is sent as the caller's byte stream, not encoded by position",
                ),
                (
                    Severity::Warning,
                    "/paths/~1anyMultipart/post/requestBody/content/multipart~1*",
                    "prefixEncoding on request body media 'multipart/*' is ignored: the media type is a range, so the body is sent as the caller's raw bytes, not encoded by position",
                ),
                (
                    Severity::Warning,
                    "/paths/~1anyItemSchema/post/requestBody/content/multipart~1*",
                    "itemEncoding on request body media 'multipart/*' is ignored: the media type is a range, so the body is sent as the caller's raw bytes, not encoded by position",
                ),
            ]
        );
    }

    #[test]
    fn a_declared_boundary_on_a_body_encoded_by_position_is_reported_as_ignored() {
        let document = operation_document(&[
            (
                "positional",
                json!({ "multipart/mixed; boundary=abc": { "schema": { "type": "array", "items": { "type": "string" } } } }),
            ),
            // Sent as the caller's own bytes, whose boundary the declared parameter describes.
            ("raw", json!({ "multipart/related; boundary=xyz": {} })),
        ]);
        let (_, diagnostics) = positional_bodies(&document);
        let reported = diagnostics
            .iter()
            .filter(|(code, ..)| code == CODE_MULTIPART_BOUNDARY_IGNORED)
            .map(|(_, severity, pointer, message)| (*severity, pointer.as_str(), message.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(
            reported,
            vec![(
                Severity::Warning,
                "/paths/~1positional/post/requestBody/content/multipart~1mixed; boundary=abc",
                "request body media 'multipart/mixed;boundary=abc' declares a boundary parameter, which is ignored: the multipart encoder sends the boundary its own bytes use",
            )]
        );
    }

    /// What a slot of array-modelled form data sends: its naming, its value's field name, whether it is required, its admitted media, their payload kinds and whether it is an upload (`None` for a styled text part), its wrapper, and how many part headers it carries.
    type FormSlotSummary = (
        PartNaming,
        String,
        bool,
        Option<(Vec<String>, Vec<PayloadKind>, bool)>,
        FieldWrapperPlan,
        usize,
    );

    fn form_slot_summary(part: &PositionalPartPlan) -> FormSlotSummary {
        assert_eq!(part.value.position, PartPosition::ByPosition);
        (
            part.naming.clone(),
            part.value.name.clone(),
            part.value.required,
            part.value.serialization.content_media().map(|media| {
                (
                    media.values.clone(),
                    media.payloads.clone(),
                    media.binary_upload,
                )
            }),
            part.value.wrapper,
            part.headers.len(),
        )
    }

    fn form_positional_summary(
        plan: Option<&BodyPlan>,
    ) -> (String, Vec<FormSlotSummary>, Option<FormSlotSummary>, usize) {
        let (media, parts) = plan
            .and_then(BodyPlan::positional_parts)
            .expect("a body encoded by position");
        (
            media.to_owned(),
            parts.prefix.iter().map(form_slot_summary).collect(),
            parts.rest.as_ref().map(form_slot_summary),
            parts.required,
        )
    }

    fn content(
        values: &[&str],
        payloads: &[PayloadKind],
        upload: bool,
    ) -> Option<(Vec<String>, Vec<PayloadKind>, bool)> {
        Some((strings(values), payloads.to_vec(), upload))
    }

    fn field_wrapper(
        wrapped: bool,
        content_type_literal: bool,
        filename: bool,
    ) -> FieldWrapperPlan {
        FieldWrapperPlan {
            wrapped,
            content_type_literal,
            filename,
        }
    }

    fn one_property(name: &str, schema: Value) -> Value {
        json!({ "type": "object", "properties": { name: schema } })
    }

    #[test]
    fn array_modelled_form_data_names_each_part_after_its_item_property() {
        // OAS 3.2 §4.14.5.3: each item of the body array is an object whose one property names its part; `file` is `{}` with a byte-only contentType, so it is an upload with a filename.
        let mut document = operation_document(&[(
            "submitForm",
            json!({ "multipart/form-data": {
                "schema": {
                    "type": "array",
                    "prefixItems": [
                        one_property("meta", json!({ "$ref": "#/components/schemas/Meta" })),
                        one_property("file", json!({}))
                    ],
                    "items": one_property("note", json!({ "type": "string" }))
                },
                "prefixEncoding": [{}, { "contentType": "image/png" }]
            } }),
        )]);
        document["components"] =
            json!({ "schemas": { "Meta": one_property("title", json!({ "type": "string" })) } });
        let (bodies, diagnostics) = positional_bodies(&document);
        assert_eq!(
            form_positional_summary(bodies["submitForm"].as_ref()),
            (
                "multipart/form-data".to_owned(),
                vec![
                    (
                        PartNaming::Named("meta".to_owned()),
                        "meta".to_owned(),
                        true,
                        content(&["application/json"], &[PayloadKind::Json], false),
                        field_wrapper(false, true, false),
                        0,
                    ),
                    (
                        PartNaming::Named("file".to_owned()),
                        "file".to_owned(),
                        true,
                        content(&["image/png"], &[PayloadKind::Binary], true),
                        field_wrapper(false, true, true),
                        0,
                    ),
                ],
                Some((
                    PartNaming::Named("note".to_owned()),
                    "note".to_owned(),
                    false,
                    content(&["text/plain"], &[PayloadKind::Text], false),
                    field_wrapper(false, true, false),
                    0,
                )),
                2,
            )
        );
        // An array schema is not an object schema whose properties name the fields, and this one names every part.
        assert_eq!(diagnostics, vec![]);
    }

    #[test]
    fn array_modelled_form_data_lets_the_caller_name_a_part_its_item_schema_does_not_name() {
        let prefix = || json!([one_property("meta", json!({ "type": "string" }))]);
        let document = operation_document(&[
            // `items: {}` constrains nothing, so a part past the prefix takes any name, and its value is an upload by the default table.
            (
                "anyRest",
                json!({ "multipart/form-data": {
                    "schema": { "type": "array", "prefixItems": prefix(), "items": {} }
                } }),
            ),
            // With `items` absent the rest opens only where `itemEncoding` describes it.
            (
                "allowedRest",
                json!({ "multipart/form-data": {
                    "schema": { "type": "array", "prefixItems": prefix() },
                    "itemEncoding": { "contentType": "text/plain" }
                } }),
            ),
            (
                "closedRest",
                json!({ "multipart/form-data": {
                    "schema": { "type": "array", "prefixItems": prefix() }
                } }),
            ),
            // The generic name/value pair: no properties, one additional property, described by `additionalProperties`.
            (
                "pairRest",
                json!({ "multipart/form-data": {
                    "schema": { "type": "array", "items": {
                        "type": "object",
                        "additionalProperties": { "type": "integer" },
                        "maxProperties": 1
                    } }
                } }),
            ),
        ]);
        let (bodies, diagnostics) = positional_bodies(&document);
        let meta = || {
            (
                PartNaming::Named("meta".to_owned()),
                "meta".to_owned(),
                true,
                content(&["text/plain"], &[PayloadKind::Text], false),
                field_wrapper(false, true, false),
                0,
            )
        };
        assert_eq!(
            form_positional_summary(bodies["anyRest"].as_ref()),
            (
                "multipart/form-data".to_owned(),
                vec![meta()],
                Some((
                    PartNaming::Caller,
                    String::new(),
                    false,
                    content(&["application/octet-stream"], &[PayloadKind::Binary], true),
                    field_wrapper(false, true, true),
                    0,
                )),
                1,
            )
        );
        assert_eq!(
            form_positional_summary(bodies["allowedRest"].as_ref()),
            (
                "multipart/form-data".to_owned(),
                vec![meta()],
                Some((
                    PartNaming::Caller,
                    String::new(),
                    false,
                    content(&["text/plain"], &[PayloadKind::Text], false),
                    field_wrapper(false, true, false),
                    0,
                )),
                1,
            )
        );
        assert_eq!(
            form_positional_summary(bodies["closedRest"].as_ref()),
            ("multipart/form-data".to_owned(), vec![meta()], None, 1)
        );
        assert_eq!(
            form_positional_summary(bodies["pairRest"].as_ref()),
            (
                "multipart/form-data".to_owned(),
                vec![],
                Some((
                    PartNaming::Caller,
                    String::new(),
                    false,
                    content(&["text/plain"], &[PayloadKind::Text], false),
                    field_wrapper(false, true, false),
                    0,
                )),
                0,
            )
        );
        assert_eq!(diagnostics, vec![]);
    }

    #[test]
    fn array_modelled_form_data_item_that_names_no_part_is_refused() {
        let two = json!({ "type": "object", "properties": { "a": { "type": "string" }, "b": { "type": "string" } } });
        let union = json!({ "oneOf": [one_property("a", json!({ "type": "string" })), one_property("b", json!({ "type": "string" }))] });
        let document = operation_document(&[
            // Item 0 has two properties and item 1 constrains nothing, which only the rest may; the rest is a union, reported once although a `prefixEncoding` entry past the prefix also takes it.
            (
                "unnamed",
                json!({ "multipart/form-data": {
                    "schema": { "type": "array", "prefixItems": [two, {}], "items": union },
                    "prefixEncoding": [{}, {}, {}]
                } }),
            ),
            // `maxProperties` other than 1 lets an item carry several parts.
            (
                "pairs",
                json!({ "multipart/form-data": {
                    "schema": { "type": "array", "items": {
                        "type": "object",
                        "additionalProperties": { "type": "string" },
                        "maxProperties": 2
                    } }
                } }),
            ),
        ]);
        let (bodies, diagnostics) = positional_bodies(&document);
        assert!(
            matches!(&bodies["unnamed"], Some(BodyPlan::Multipart { fields, .. }) if fields.is_empty()),
            "{:#?}",
            bodies["unnamed"]
        );
        assert_eq!(
            diagnostics
                .iter()
                .map(|(code, severity, pointer, message)| (
                    code.as_str(),
                    *severity,
                    pointer.as_str(),
                    message.as_str()
                ))
                .collect::<Vec<_>>(),
            vec![
                (
                    CODE_FORM_SCHEMA_PROPERTIES,
                    Severity::Error,
                    "/paths/~1unnamed/post/requestBody/content/multipart~1form-data",
                    "OpenAPI 3.2 array-modelled multipart/form-data needs each item schema to name its part, as an object with exactly one property, which names the part, or as an object with no properties, an additionalProperties schema (not true) and maxProperties: 1, which lets the caller name it; item 0 is neither",
                ),
                (
                    CODE_FORM_SCHEMA_PROPERTIES,
                    Severity::Error,
                    "/paths/~1unnamed/post/requestBody/content/multipart~1form-data",
                    "OpenAPI 3.2 array-modelled multipart/form-data needs each item schema to name its part, as an object with exactly one property, which names the part, or as an object with no properties, an additionalProperties schema (not true) and maxProperties: 1, which lets the caller name it; item 1 is neither",
                ),
                (
                    CODE_FORM_SCHEMA_PROPERTIES,
                    Severity::Error,
                    "/paths/~1unnamed/post/requestBody/content/multipart~1form-data",
                    "OpenAPI 3.2 array-modelled multipart/form-data needs each item schema to name its part, as an object with exactly one property, which names the part, or as an object with no properties, an additionalProperties schema (not true) and maxProperties: 1, which lets the caller name it, and the items past prefixItems may instead constrain nothing (items: {}); the item schema of the items from item 2 on is none of these",
                ),
                (
                    CODE_FORM_SCHEMA_PROPERTIES,
                    Severity::Error,
                    "/paths/~1pairs/post/requestBody/content/multipart~1form-data",
                    "OpenAPI 3.2 array-modelled multipart/form-data needs each item schema to name its part, as an object with exactly one property, which names the part, or as an object with no properties, an additionalProperties schema (not true) and maxProperties: 1, which lets the caller name it, and the items past prefixItems may instead constrain nothing (items: {}); the item schema of the items from item 0 on is none of these",
                ),
            ]
        );
    }

    #[test]
    fn an_unconstrained_multipart_body_that_is_not_form_data_says_it_sends_the_callers_bytes() {
        for version in ["3.0.3", "3.1.0", "3.2.0"] {
            let mut document = operation_document(&[
                ("mixed", json!({ "multipart/mixed": {} })),
                ("json", json!({ "application/json": {} })),
                ("multipartJson", json!({ "multipart/x+json": {} })),
                ("range", json!({ "multipart/*": { "schema": {} } })),
                ("formData", json!({ "multipart/form-data": {} })),
                (
                    "urlencoded",
                    json!({ "application/x-www-form-urlencoded": {} }),
                ),
            ]);
            document["openapi"] = json!(version);
            let (bodies, diagnostics) = positional_bodies(&document);
            assert!(
                matches!(&bodies["mixed"], Some(BodyPlan::TopLevelBinary { .. })),
                "{version}: {:#?}",
                bodies["mixed"]
            );
            // A JSON body with no schema raises no OASTS5113, and a `+json` multipart key is planned as one.
            for id in ["json", "multipartJson"] {
                assert!(
                    matches!(&bodies[id], Some(BodyPlan::Json { .. })),
                    "{version} {id}: {:#?}",
                    bodies[id]
                );
            }
            let range_arm = bodies["range"]
                .as_ref()
                .and_then(BodyPlan::discriminated_arms)
                .map(|(arms, _)| arms[0].plan.clone());
            assert!(
                matches!(range_arm, Some(BodyPlan::TopLevelBinary { .. })),
                "{version}: {range_arm:#?}"
            );
            assert_eq!(
                diagnostics
                    .iter()
                    .filter(|(code, ..)| code == CODE_FORM_SCHEMA_UNCONSTRAINED)
                    .map(|(_, severity, pointer, message)| (
                        *severity,
                        pointer.as_str(),
                        message.as_str()
                    ))
                    .collect::<Vec<_>>(),
                vec![
                    (
                        Severity::Warning,
                        "/paths/~1mixed/post/requestBody/content/multipart~1mixed",
                        "request media 'multipart/mixed' declares no schema, or one that constrains nothing, so oasts frames no parts and sends the caller's bytes as the body"
                    ),
                    (
                        Severity::Warning,
                        "/paths/~1range/post/requestBody/content/multipart~1*",
                        "request media 'multipart/*' declares no schema, or one that constrains nothing, so oasts frames no parts and sends the caller's bytes as the body"
                    ),
                    (
                        Severity::Warning,
                        "/paths/~1formData/post/requestBody/content/multipart~1form-data",
                        "request media 'multipart/form-data' declares no schema properties, so its encoder carries no fields and sends an empty body"
                    ),
                    (
                        Severity::Warning,
                        "/paths/~1urlencoded/post/requestBody/content/application~1x-www-form-urlencoded",
                        "request media 'application/x-www-form-urlencoded' declares no schema properties, so its encoder carries no fields and sends an empty body"
                    ),
                ],
                "{version}"
            );
        }
    }

    #[test]
    fn a_multipart_body_sent_as_the_callers_bytes_gets_one_diagnostic_naming_its_schema() {
        let object = json!({ "type": "object", "properties": { "a": { "type": "string" } } });
        for version in ["3.0.3", "3.1.0", "3.2.0"] {
            let nullable_object = if version == "3.0.3" {
                json!({ "type": "object", "nullable": true, "properties": { "a": { "type": "string" } } })
            } else {
                json!({ "type": ["object", "null"], "properties": { "a": { "type": "string" } } })
            };
            let mut document = operation_document(&[
                (
                    "binary",
                    json!({ "multipart/mixed": { "schema": { "type": "string", "format": "binary" } } }),
                ),
                (
                    "reference",
                    json!({ "multipart/mixed": { "schema": { "$ref": "#/components/schemas/Bytes" } } }),
                ),
                (
                    "alternatives",
                    json!({ "multipart/mixed": { "schema": { "oneOf": [object, { "type": "string" }] } } }),
                ),
                (
                    "object",
                    json!({ "multipart/related": {
                        "schema": object,
                        "encoding": { "a": { "headers": { "X-Rev": { "schema": { "type": "string" } } } } }
                    } }),
                ),
                (
                    "nullableObject",
                    json!({ "multipart/mixed": { "schema": nullable_object } }),
                ),
                (
                    "range",
                    json!({ "multipart/*": { "schema": { "type": "string" } } }),
                ),
                (
                    "streamed",
                    json!({ "multipart/mixed": { "schema": object, "x-oasts-streaming": true } }),
                ),
                (
                    "array",
                    json!({ "multipart/mixed": { "schema": { "type": "array", "items": { "type": "string" } } } }),
                ),
                // A schema that admits an array among other values is refused in every version: it is not an array schema, so even OpenAPI 3.2 does not encode it by position.
                (
                    "partialArray",
                    json!({ "multipart/mixed": { "schema": { "oneOf": [
                        { "type": "string" },
                        { "type": "array", "items": { "type": "string" } }
                    ] } } }),
                ),
                (
                    "discriminated",
                    json!({
                        "multipart/mixed": { "schema": { "type": "string" } },
                        "application/json": { "schema": object }
                    }),
                ),
            ]);
            document["openapi"] = json!(version);
            document["components"] =
                json!({ "schemas": { "Bytes": { "type": "string", "format": "binary" } } });
            let (bodies, diagnostics) = positional_bodies(&document);
            for id in [
                "binary",
                "reference",
                "alternatives",
                "object",
                "nullableObject",
            ] {
                assert!(
                    matches!(&bodies[id], Some(BodyPlan::TopLevelBinary { .. })),
                    "{version} {id}: {:#?}",
                    bodies[id]
                );
            }
            assert!(
                matches!(&bodies["streamed"], Some(BodyPlan::TopLevelStream { .. })),
                "{version}: {:#?}",
                bodies["streamed"]
            );
            for id in ["range", "discriminated"] {
                let arm = bodies[id].as_ref().and_then(|plan| {
                    plan.plan_for(if id == "range" {
                        "multipart/*"
                    } else {
                        "multipart/mixed"
                    })
                });
                assert!(
                    matches!(arm, Some(BodyPlan::TopLevelBinary { .. })),
                    "{version} {id}: {arm:#?}"
                );
            }
            let neither = |media: &str| {
                format!(
                    "request media '{media}' declares a schema that is neither an object schema nor an array schema, so oasts frames no parts and sends the caller's bytes as the body"
                )
            };
            let object_schema = |media: &str| {
                format!(
                    "request media '{media}' declares an object schema, whose properties oasts frames as parts only for multipart/form-data, so oasts sends the caller's bytes as the body"
                )
            };
            let warning = |path: &str, media: &str, message: String| {
                (
                    CODE_FORM_SCHEMA_UNCONSTRAINED.to_owned(),
                    Severity::Warning,
                    format!(
                        "/paths/~1{path}/post/requestBody/content/{}",
                        media.replace('/', "~1")
                    ),
                    message,
                )
            };
            let mut expected = vec![
                warning("binary", "multipart/mixed", neither("multipart/mixed")),
                warning("reference", "multipart/mixed", neither("multipart/mixed")),
                warning(
                    "alternatives",
                    "multipart/mixed",
                    neither("multipart/mixed"),
                ),
                warning(
                    "object",
                    "multipart/related",
                    object_schema("multipart/related"),
                ),
                warning(
                    "nullableObject",
                    "multipart/mixed",
                    object_schema("multipart/mixed"),
                ),
                warning("range", "multipart/*", neither("multipart/*")),
                warning(
                    "streamed",
                    "multipart/mixed",
                    object_schema("multipart/mixed"),
                ),
            ];
            // Only OpenAPI 3.2 encodes an array schema by position; before it the array is refused as it was.
            if version != "3.2.0" {
                expected.push((
                    CODE_FORM_SCHEMA_PROPERTIES.to_owned(),
                    Severity::Error,
                    "/paths/~1array/post/requestBody/content/multipart~1mixed".to_owned(),
                    "request media 'multipart/mixed' declares a schema that admits an array, whose items oasts frames as parts only for an OpenAPI 3.2 array schema on a concrete media type not marked x-oasts-streaming, so the body is refused rather than sent as the caller's bytes".to_owned(),
                ));
            }
            expected.push((
                CODE_FORM_SCHEMA_PROPERTIES.to_owned(),
                Severity::Error,
                "/paths/~1partialArray/post/requestBody/content/multipart~1mixed".to_owned(),
                "request media 'multipart/mixed' declares a schema that admits an array, whose items oasts frames as parts only for an OpenAPI 3.2 array schema on a concrete media type not marked x-oasts-streaming, so the body is refused rather than sent as the caller's bytes".to_owned(),
            ));
            expected.push(warning(
                "discriminated",
                "multipart/mixed",
                neither("multipart/mixed"),
            ));
            assert_eq!(diagnostics, expected, "{version}");
        }
    }

    #[test]
    fn a_json_multipart_body_is_not_diagnosed_as_parts() {
        let string = json!({ "type": "string" });
        for version in ["3.0.3", "3.1.0", "3.2.0"] {
            let mut document = operation_document(&[
                ("text", json!({ "multipart/x+json": { "schema": string } })),
                (
                    "object",
                    json!({ "multipart/x+json": {
                        "schema": { "type": "object", "properties": { "a": string } },
                        "encoding": { "a": { "headers": { "X-Rev": { "schema": string } } } }
                    } }),
                ),
                (
                    "array",
                    json!({ "multipart/x+json": { "schema": { "type": "array", "items": string } } }),
                ),
                // Marked as a stream, the same key is the caller's bytes.
                (
                    "streamed",
                    json!({ "multipart/x+json": { "schema": string, "x-oasts-streaming": true } }),
                ),
            ]);
            document["openapi"] = json!(version);
            let (bodies, diagnostics) = positional_bodies(&document);
            for id in ["text", "object", "array"] {
                assert!(
                    matches!(&bodies[id], Some(BodyPlan::Json { .. })),
                    "{version} {id}: {:#?}",
                    bodies[id]
                );
            }
            assert!(
                matches!(&bodies["streamed"], Some(BodyPlan::TopLevelStream { .. })),
                "{version}: {:#?}",
                bodies["streamed"]
            );
            assert_eq!(
                diagnostics,
                [(
                    CODE_FORM_SCHEMA_UNCONSTRAINED.to_owned(),
                    Severity::Warning,
                    "/paths/~1streamed/post/requestBody/content/multipart~1x+json".to_owned(),
                    "request media 'multipart/x+json' declares a schema that is neither an object schema nor an array schema, so oasts frames no parts and sends the caller's bytes as the body".to_owned(),
                )],
                "{version}"
            );
        }
    }

    #[test]
    fn array_modelled_form_data_parts_are_diagnosed_as_form_fields() {
        let document = operation_document(&[
            (
                "encoded",
                json!({ "multipart/form-data; boundary=abc": {
                    "schema": { "type": "array", "prefixItems": [
                        one_property("tags", json!({ "type": "array", "items": { "type": "string" } })),
                        one_property("count", json!({ "type": "integer" })),
                        one_property("bad\u{1}", json!({ "type": "string" })),
                        one_property("doc", json!({ "type": "string" })),
                        one_property("obj", json!({ "type": "object", "properties": { "x": { "type": "string" } } }))
                    ], "items": {} },
                    "prefixEncoding": [
                        { "style": "form", "explode": true, "contentType": "text/plain" },
                        { "style": "form", "explode": false },
                        {},
                        { "contentType": "text/plain; charset=\u{1}", "headers": {
                            "Content-Disposition": { "schema": { "const": "attachment" } },
                            "X-Trace": { "schema": { "type": "string" } },
                            "X Trace": { "schema": { "type": "string" } }
                        } },
                        { "style": "deepObject", "explode": true }
                    ],
                    "itemEncoding": { "headers": { "Content-Disposition": { "schema": { "const": "attachment" } } } }
                } }),
            ),
            // A `prefixEncoding` entry past the prefix and the rest both take the rest schema, whose name is reported once.
            (
                "repeated",
                json!({ "multipart/form-data": {
                    "schema": { "type": "array", "items": one_property("bad\u{1}", json!({ "type": "string" })) },
                    "prefixEncoding": [{}]
                } }),
            ),
            // By-name `encoding` on array-modelled form data describes no part.
            (
                "byName",
                json!({ "multipart/form-data": {
                    "schema": { "type": "array", "items": one_property("note", json!({ "type": "string" })) },
                    "encoding": { "note": { "contentType": "text/plain" } }
                } }),
            ),
        ]);
        let (bodies, diagnostics) = positional_bodies(&document);
        let (_, prefix, _, _) = form_positional_summary(bodies["encoded"].as_ref());
        // The styled array ignores its style and contentType and goes JSON; the styled integer keeps the style path.
        assert_eq!(
            prefix[0].3,
            content(&["application/json"], &[PayloadKind::Json], false)
        );
        assert_eq!(prefix[1].3, None);
        assert_eq!(
            diagnostics
                .iter()
                .map(|(code, severity, pointer, message)| (
                    code.as_str(),
                    *severity,
                    pointer.as_str(),
                    message.as_str()
                ))
                .collect::<Vec<_>>(),
            vec![
                (
                    CODE_MULTIPART_BOUNDARY_IGNORED,
                    Severity::Warning,
                    "/paths/~1encoded/post/requestBody/content/multipart~1form-data; boundary=abc",
                    "request body media 'multipart/form-data;boundary=abc' declares a boundary parameter, which is ignored: the multipart encoder sends the boundary its own bytes use",
                ),
                (
                    CODE_ARRAY_FORM_DATA_ENCODING_IGNORED,
                    Severity::Warning,
                    "/paths/~1encoded/post/requestBody/content/multipart~1form-data; boundary=abc/prefixEncoding/0",
                    "style, explode and allowReserved on the multipart/form-data part 'tags' are ignored, and so is its contentType: its value is an array or an object, which a part encoded by position sends as JSON",
                ),
                (
                    "OASTS5101",
                    Severity::Error,
                    "/paths/~1encoded/post/requestBody/content/multipart~1form-data; boundary=abc/schema/prefixItems/2/properties/bad\u{1}",
                    "multipart field name \"bad\\u{1}\" contains a control byte and cannot be represented",
                ),
                (
                    "OASTS5105",
                    Severity::Error,
                    "/paths/~1encoded/post/requestBody/content/multipart~1form-data; boundary=abc/prefixEncoding/3",
                    "encoding contentType value \"text/plain; charset=\\u{1}\" is malformed or has a control/non-ASCII parameter value",
                ),
                (
                    "OASTS5103",
                    Severity::Error,
                    "/paths/~1encoded/post/requestBody/content/multipart~1form-data; boundary=abc/prefixEncoding/3/headers/Content-Disposition",
                    "declared Content-Disposition for field 'doc' does not admit the encoder-owned value",
                ),
                (
                    "OASTS5104",
                    Severity::Warning,
                    "/paths/~1encoded/post/requestBody/content/multipart~1form-data; boundary=abc/prefixEncoding/3/headers/X-Trace",
                    "multipart field 'doc' declares header 'X-Trace', but it is never emitted because RFC 7578 §4.8 permits only Content-Disposition, Content-Type, and Content-Transfer-Encoding part headers",
                ),
                // A form-data part header is never sent, so a name that is not a token gets no OASTS5115 as a positional part header would.
                (
                    "OASTS5104",
                    Severity::Warning,
                    "/paths/~1encoded/post/requestBody/content/multipart~1form-data; boundary=abc/prefixEncoding/3/headers/X Trace",
                    "multipart field 'doc' declares header 'X Trace', but it is never emitted because RFC 7578 §4.8 permits only Content-Disposition, Content-Type, and Content-Transfer-Encoding part headers",
                ),
                (
                    CODE_ARRAY_FORM_DATA_ENCODING_IGNORED,
                    Severity::Warning,
                    "/paths/~1encoded/post/requestBody/content/multipart~1form-data; boundary=abc/prefixEncoding/4",
                    "style, explode and allowReserved on the multipart/form-data part 'obj' are ignored: its value is an array or an object, which a part encoded by position sends as JSON",
                ),
                (
                    "OASTS5101",
                    Severity::Error,
                    "/paths/~1repeated/post/requestBody/content/multipart~1form-data/schema/items/properties/bad\u{1}",
                    "multipart field name \"bad\\u{1}\" contains a control byte and cannot be represented",
                ),
                (
                    CODE_ARRAY_FORM_DATA_ENCODING_IGNORED,
                    Severity::Warning,
                    "/paths/~1byName/post/requestBody/content/multipart~1form-data/encoding/note",
                    "encoding 'note' on request body media 'multipart/form-data' is ignored: array-modelled multipart/form-data is encoded by position, so only prefixEncoding and itemEncoding apply",
                ),
            ]
        );
    }

    #[test]
    fn form_data_with_an_array_schema_is_array_modelled_only_where_oasts_frames_it_by_position() {
        let array = || json!({ "type": "array", "items": one_property("note", json!({ "type": "string" })) });
        let generic = "request media 'multipart/form-data' schema declares no object properties to correlate with encoded field names";
        let mut document = operation_document(&[
            (
                "itemSchema",
                json!({ "multipart/form-data": { "schema": array(), "itemSchema": { "type": "string" } } }),
            ),
            (
                "streamed",
                json!({ "multipart/form-data": { "schema": array(), "x-oasts-streaming": true } }),
            ),
            (
                "anyMultipart",
                json!({ "multipart/*": { "schema": array() } }),
            ),
        ]);
        let (bodies, diagnostics) = positional_bodies(&document);
        assert!(
            matches!(&bodies["itemSchema"], Some(BodyPlan::TopLevelBinary { .. })),
            "{:#?}",
            bodies["itemSchema"]
        );
        assert!(
            matches!(
                bodies["streamed"],
                Some(BodyPlan::TopLevelStream { items: None, .. })
            ),
            "{:#?}",
            bodies["streamed"]
        );
        let any_arm = bodies["anyMultipart"]
            .as_ref()
            .and_then(BodyPlan::discriminated_arms)
            .map(|(arms, _)| arms[0].plan.clone());
        assert!(
            matches!(any_arm, Some(BodyPlan::TopLevelBinary { .. })),
            "{any_arm:#?}"
        );
        // The by-name refusal stays as it was for the media types not encoded by position, and a stream's item schema is refused as an item of array-modelled form data is.
        let refusals = diagnostics
            .iter()
            .filter(|(code, ..)| code == CODE_FORM_SCHEMA_PROPERTIES)
            .map(|(_, _, pointer, message)| (pointer.as_str(), message.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(
            refusals,
            vec![
                (
                    "/paths/~1itemSchema/post/requestBody/content/multipart~1form-data",
                    "OpenAPI 3.2 multipart/form-data streamed by itemSchema needs its item schema to name each part: an object with exactly one property names it, since the property name of each item populates its part's Content-Disposition name (OpenAPI 3.2 §4.14.5.3), and an item schema that constrains nothing ({}) or an object with no properties, an additionalProperties schema (not true) and maxProperties: 1 lets the caller name it; the itemSchema of request body media 'multipart/form-data' is none of these"
                ),
                (
                    "/paths/~1streamed/post/requestBody/content/multipart~1form-data",
                    generic
                ),
                (
                    "/paths/~1anyMultipart/post/requestBody/content/multipart~1*",
                    "request media 'multipart/*' declares a schema that admits an array, whose items oasts frames as parts only for an OpenAPI 3.2 array schema on a concrete media type not marked x-oasts-streaming, so the body is refused rather than sent as the caller's bytes"
                ),
            ]
        );
        document["openapi"] = json!("3.1.1");
        document["paths"] = operation_document(&[(
            "older",
            json!({ "multipart/form-data": { "schema": array() } }),
        )])["paths"]
            .clone();
        let (bodies, diagnostics) = positional_bodies(&document);
        assert!(
            matches!(&bodies["older"], Some(BodyPlan::Multipart { fields, .. }) if fields.is_empty()),
            "{:#?}",
            bodies["older"]
        );
        assert_eq!(
            diagnostics
                .iter()
                .map(|(code, _, _, message)| (code.as_str(), message.as_str()))
                .collect::<Vec<_>>(),
            vec![(CODE_FORM_SCHEMA_PROPERTIES, generic)]
        );
    }

    /// A GET operation per entry, each answering 200 with the given content, in the given OpenAPI version.
    fn response_document(version: &str, operations: &[(&str, Value)]) -> Value {
        let paths = operations
            .iter()
            .map(|(id, content)| {
                (
                    format!("/{id}"),
                    json!({ "get": {
                        "operationId": id,
                        "responses": { "200": { "description": "ok", "content": content } }
                    } }),
                )
            })
            .collect::<serde_json::Map<_, _>>();
        json!({
            "openapi": version,
            "info": { "title": "t", "version": "1" },
            "components": { "schemas": {
                "List": { "type": "array", "items": { "type": "string" } },
                "Meta": { "type": "object", "properties": { "title": { "type": "string" } } }
            } },
            "paths": paths
        })
    }

    /// The first response media plan of every operation, by operation id, and every diagnostic the client model reported.
    fn response_plans(
        document: &Value,
    ) -> (
        std::collections::BTreeMap<String, ResponseMediaPlan>,
        Vec<ReportedDiagnostic>,
    ) {
        let (_temp, analyzed, config, parse) = analyzed_with_diagnostics(
            document,
            json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
        );
        assert!(!parse.has_errors(), "{:#?}", parse.as_slice());
        let mut sink = DiagnosticSink::new();
        let model = build_client_model(&analyzed, &config, &mut sink);
        let plans = model
            .operations
            .iter()
            .map(|plan| {
                (
                    analyzed.ir.operations[plan.operation_index]
                        .operation_id
                        .clone()
                        .unwrap_or_default(),
                    plan.response_table[0].media[0].clone(),
                )
            })
            .collect();
        let diagnostics = sink
            .as_slice()
            .iter()
            .map(|diagnostic| {
                (
                    diagnostic.code.to_owned(),
                    diagnostic.severity,
                    diagnostic
                        .json_pointer
                        .as_deref()
                        .unwrap_or_default()
                        .to_owned(),
                    diagnostic.message.clone(),
                )
            })
            .collect();
        (plans, diagnostics)
    }

    /// What one slot of a response decoded by position decodes: its naming, its payload kind, and the headers it surfaces with whether each is required.
    type ResponseSlotSummary = (PartNaming, MultipartResponsePayload, Vec<(String, bool)>);

    fn response_slot_summary(part: &PositionalResponsePart) -> ResponseSlotSummary {
        (
            part.naming.clone(),
            part.shape.payload,
            part.headers
                .iter()
                .map(|header| (header.name.clone(), header.required))
                .collect(),
        )
    }

    /// A positional response plan as its prefix slots, its rest slot, the required count and whether it is closed.
    fn positional_response_summary(
        plan: &ResponseMediaPlan,
    ) -> (
        Vec<ResponseSlotSummary>,
        Option<ResponseSlotSummary>,
        usize,
        bool,
    ) {
        let positional = plan
            .multipart
            .as_ref()
            .and_then(MultipartResponsePlan::as_positional)
            .expect("a response decoded by position");
        (
            positional
                .prefix
                .iter()
                .map(response_slot_summary)
                .collect(),
            positional.rest.as_ref().map(response_slot_summary),
            positional.required,
            positional.closed,
        )
    }

    #[test]
    fn a_multipart_response_is_decoded_by_position_where_its_schema_orders_the_parts() {
        let array = || json!({ "type": "array", "items": { "type": "string" } });
        let object = || json!({ "type": "object", "properties": { "note": { "type": "string" } } });
        let document = response_document(
            "3.2.0",
            &[
                ("array", json!({ "multipart/mixed": { "schema": array() } })),
                ("absent", json!({ "multipart/mixed": {} })),
                ("empty", json!({ "multipart/mixed": { "schema": {} } })),
                (
                    "annotated",
                    json!({ "multipart/mixed": { "schema": { "description": "any parts" } } }),
                ),
                (
                    "object",
                    json!({ "multipart/mixed": { "schema": object() } }),
                ),
                (
                    "composed",
                    json!({ "multipart/mixed": { "schema": { "$ref": "#/components/schemas/List", "prefixItems": [{ "type": "string" }] } } }),
                ),
                (
                    "itemSchema",
                    json!({ "multipart/mixed": { "schema": array(), "itemSchema": { "type": "string" } } }),
                ),
                ("range", json!({ "multipart/*": { "schema": array() } })),
                (
                    "formArray",
                    json!({ "multipart/form-data": { "schema": { "type": "array", "items": object() } } }),
                ),
                (
                    "formObject",
                    json!({ "multipart/form-data": { "schema": object() } }),
                ),
                ("formAbsent", json!({ "multipart/form-data": {} })),
                (
                    "streamed",
                    json!({ "multipart/mixed": { "schema": array(), "x-oasts-streaming": true } }),
                ),
            ],
        );
        let (plans, diagnostics) = response_plans(&document);
        let decoders = plans
            .iter()
            .map(|(id, plan)| (id.as_str(), plan.decoder))
            .collect::<Vec<_>>();
        assert_eq!(
            decoders,
            vec![
                ("absent", DecoderClass::MultipartPositional),
                ("annotated", DecoderClass::MultipartPositional),
                ("array", DecoderClass::MultipartPositional),
                ("composed", DecoderClass::MultipartUnnamed),
                ("empty", DecoderClass::MultipartPositional),
                ("formAbsent", DecoderClass::Multipart),
                ("formArray", DecoderClass::MultipartPositional),
                ("formObject", DecoderClass::Multipart),
                (
                    "itemSchema",
                    DecoderClass::Streaming(StreamKind::Sequence(SequenceKind::Multipart))
                ),
                ("object", DecoderClass::MultipartUnnamed),
                ("range", DecoderClass::MultipartUnnamed),
                ("streamed", DecoderClass::Streaming(StreamKind::Raw)),
            ]
        );
        // A plan is built exactly for the media decoded by position, by name or streamed.
        let planned = plans
            .iter()
            .filter(|(_, plan)| plan.multipart.is_some())
            .map(|(id, _)| id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            planned,
            [
                "absent",
                "annotated",
                "array",
                "empty",
                "formAbsent",
                "formArray",
                "formObject",
                "itemSchema"
            ]
        );
        let refused = diagnostics
            .iter()
            .filter(|(code, ..)| code == "OASTS5202")
            .map(|(_, severity, pointer, message)| (*severity, pointer.as_str(), message.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(
            refused,
            vec![
                (
                    Severity::Error,
                    "/paths/~1object/get/responses/200/content/multipart~1mixed",
                    "in OpenAPI 3.2 a multipart response other than multipart/form-data is decoded by position when its schema is an array schema or unconstrained; response media 'multipart/mixed' declares a schema that is neither",
                ),
                (
                    Severity::Error,
                    "/paths/~1composed/get/responses/200/content/multipart~1mixed",
                    "in OpenAPI 3.2 a multipart response other than multipart/form-data is decoded by position when its schema is an array schema or unconstrained; response media 'multipart/mixed' declares a schema that is neither",
                ),
                (
                    Severity::Error,
                    "/paths/~1range/get/responses/200/content/multipart~1*",
                    "multipart response media 'multipart/*' has no part-to-property mapping; only multipart/form-data names its parts (RFC 7578 section 4.2 Content-Disposition), so nothing decides which declared property a part belongs to",
                ),
            ]
        );
    }

    #[test]
    fn a_streamed_multipart_request_body_whose_item_schema_admits_no_part_fails_every_call() {
        // `itemSchema: false` admits no item (§4.14.3.1.1), and the only input it types, an empty iterable, errors the body once fetch reads it, since a multipart body carries at least one part (RFC 2046 §5.1.1).
        let document = operation_document(&[
            (
                "mixed",
                json!({ "multipart/mixed": { "itemSchema": false } }),
            ),
            (
                "form",
                json!({ "multipart/form-data": { "itemSchema": false } }),
            ),
            (
                "one",
                json!({ "multipart/mixed": { "itemSchema": { "type": "string" } } }),
            ),
        ]);
        let (bodies, mut diagnostics) = positional_bodies(&document);
        diagnostics.sort_by(|left, right| left.2.cmp(&right.2).then(left.0.cmp(&right.0)));
        assert!(
            matches!(&bodies["mixed"], Some(BodyPlan::MultipartSequence { part, .. }) if matches!(part.value.schema, SchemaNode::Never { .. })),
            "{:#?}",
            bodies["mixed"]
        );
        let message = |media: &str| {
            format!(
                "request body media '{media}' streams its parts by itemSchema but its item schema admits no part, and a multipart body carries at least one part (RFC 2046 §5.1.1), so every call with this body fails with outcome \"network\" once its stream is read"
            )
        };
        assert_eq!(
            diagnostics
                .iter()
                .map(|(code, severity, pointer, message)| (
                    code.as_str(),
                    *severity,
                    pointer.as_str(),
                    message.as_str()
                ))
                .filter(|(code, ..)| *code == CODE_MULTIPART_BODY_UNSENDABLE
                    || *code == CODE_FORM_SCHEMA_PROPERTIES)
                .map(|(code, severity, pointer, message)| (
                    code,
                    severity,
                    pointer,
                    message.starts_with("request body media")
                ))
                .collect::<Vec<_>>(),
            vec![
                (
                    CODE_FORM_SCHEMA_PROPERTIES,
                    Severity::Error,
                    "/paths/~1form/post/requestBody/content/multipart~1form-data",
                    false
                ),
                (
                    CODE_MULTIPART_BODY_UNSENDABLE,
                    Severity::Warning,
                    "/paths/~1form/post/requestBody/content/multipart~1form-data",
                    true
                ),
                (
                    CODE_MULTIPART_BODY_UNSENDABLE,
                    Severity::Warning,
                    "/paths/~1mixed/post/requestBody/content/multipart~1mixed",
                    true
                ),
            ]
        );
        let no_part = diagnostics
            .iter()
            .filter(|(code, ..)| code == CODE_MULTIPART_BODY_UNSENDABLE)
            .map(|(.., message)| message.clone())
            .collect::<Vec<_>>();
        assert_eq!(
            no_part,
            [message("multipart/form-data"), message("multipart/mixed")]
        );
    }

    /// The OASTS5119 and OASTS5121 warnings of a document as (code, severity, pointer, message), ordered by pointer.
    fn inhabitance_warnings(document: &Value) -> Vec<ReportedDiagnostic> {
        let (_, mut diagnostics) = positional_bodies(document);
        diagnostics.retain(|(code, ..)| {
            code == CODE_MULTIPART_BODY_UNSENDABLE || code == CODE_POSITIONAL_BODY_UNSATISFIABLE
        });
        diagnostics.sort_by(|left, right| left.2.cmp(&right.2));
        diagnostics
    }

    fn warning(code: &str, pointer: &str, message: &str) -> ReportedDiagnostic {
        (
            code.to_owned(),
            Severity::Warning,
            pointer.to_owned(),
            message.to_owned(),
        )
    }

    fn mixed(schema: Value) -> Value {
        json!({ "multipart/mixed": { "schema": schema } })
    }

    #[test]
    fn a_positional_request_body_whose_every_body_needs_a_part_no_call_can_send_warns_with_the_outcomes_it_has()
     {
        let operations = [
            // No slot: `items: false` with `minItems` is also refused by validation; with `maxItems: 0` it is not, since `[]` satisfies its schema.
            (
                "emptyMin",
                mixed(json!({ "type": "array", "items": false, "minItems": 1 })),
            ),
            (
                "falseMaxZero",
                mixed(json!({ "type": "array", "items": false, "maxItems": 0 })),
            ),
            // A required slot, a rest every body reaches, and a rest `minItems` reaches, each admitting only null.
            (
                "nullSlot",
                mixed(
                    json!({ "type": "array", "prefixItems": [{ "type": "null" }, { "type": "string" }], "items": false }),
                ),
            ),
            (
                "nullRest",
                mixed(json!({ "type": "array", "items": { "type": "null" } })),
            ),
            (
                "nullRestMin",
                mixed(
                    json!({ "type": "array", "prefixItems": [{ "type": "string" }], "items": { "type": "null" }, "minItems": 2 }),
                ),
            ),
            // `minItems` above the folded tuple leaves shorter tuples type-correct, and `maxItems` never bounds the tuple.
            (
                "nullRestFar",
                mixed(
                    json!({ "type": "array", "prefixItems": [{ "type": "string" }], "items": { "type": "null" }, "minItems": 12 }),
                ),
            ),
            (
                "nullSlotMax",
                mixed(
                    json!({ "type": "array", "prefixItems": [{ "type": "null" }], "items": { "type": "string" }, "maxItems": 3 }),
                ),
            ),
            (
                "nullSlotFarMax",
                mixed(
                    json!({ "type": "array", "prefixItems": [{ "type": "string" }], "items": { "type": "null" }, "minItems": 10, "maxItems": 20 }),
                ),
            ),
            // A null slot beside a contradiction no body satisfies: a count, a slot admitting no value, and a count only the unsent rest could meet.
            (
                "nullSlotCount",
                mixed(
                    json!({ "type": "array", "prefixItems": [{ "type": "null" }, { "type": "string" }], "maxItems": 1 }),
                ),
            ),
            (
                "nullAndNever",
                mixed(
                    json!({ "type": "array", "prefixItems": [false, { "type": "null" }], "items": false }),
                ),
            ),
            (
                "nullUnsendable",
                mixed(
                    json!({ "type": "array", "prefixItems": [{ "type": "null" }], "minItems": 2 }),
                ),
            ),
            // `maxItems: 1` refuses a call with more than one part, and `uniqueItems` and `contains` compare part values, which validation refuses a call for first.
            (
                "nullSlotMaxOne",
                mixed(
                    json!({ "type": "array", "prefixItems": [{ "type": "null" }], "items": { "type": "string" }, "maxItems": 1 }),
                ),
            ),
            (
                "uniqueNull",
                mixed(
                    json!({ "type": "array", "items": { "type": "null" }, "minItems": 2, "uniqueItems": true }),
                ),
            ),
            (
                "containsNull",
                mixed(
                    json!({ "type": "array", "prefixItems": [{ "type": "null" }, { "type": "string" }], "items": false, "contains": { "type": "integer" } }),
                ),
            ),
            (
                "comparedMax",
                mixed(
                    json!({ "type": "array", "prefixItems": [{ "type": "null" }], "items": { "type": "string" }, "maxItems": 3, "uniqueItems": true, "contains": { "type": "string" } }),
                ),
            ),
            // A null-only slot under JSON fails the same way.
            (
                "nullJson",
                json!({ "multipart/mixed": {
                "schema": { "type": "array", "prefixItems": [{ "type": "null" }] },
                "prefixEncoding": [{ "contentType": "application/json" }]
            } }),
            ),
            // A caller-named slot is not validated, so a member value admitting nothing leaves only a member the encoder refuses.
            (
                "callerNothing",
                json!({ "multipart/form-data": { "schema": {
                "type": "array",
                "prefixItems": [{ "type": "object", "additionalProperties": { "not": {} }, "maxProperties": 1 }],
                "items": false
            } } }),
            ),
            (
                "callerNull",
                json!({ "multipart/form-data": { "schema": {
                "type": "array",
                "items": { "type": "object", "additionalProperties": { "type": "null" }, "maxProperties": 1 }
            } } }),
            ),
            // Calls that can send something: a null slot carried as bytes, typeless or under an unframed multipart media; a nullable slot; an optional null-only slot; a count the slots meet.
            (
                "constNull",
                mixed(json!({ "type": "array", "prefixItems": [{ "const": null }] })),
            ),
            (
                "unframedNull",
                json!({ "multipart/mixed": {
                "schema": { "type": "array", "prefixItems": [{ "type": "null" }] },
                "prefixEncoding": [{ "contentType": "multipart/mixed" }]
            } }),
            ),
            (
                "nullable",
                mixed(json!({ "type": "array", "prefixItems": [{ "type": ["string", "null"] }] })),
            ),
            (
                "optionalNull",
                json!({ "multipart/mixed": {
                "schema": { "type": "array", "prefixItems": [{ "type": "string" }], "items": { "type": "null" } },
                "prefixEncoding": [{}, {}]
            } }),
            ),
            (
                "sendTriple",
                json!({ "multipart/mixed": {
                "schema": { "type": "array", "items": { "type": "string" }, "minItems": 3, "maxItems": 3 },
                "itemEncoding": { "contentType": "text/plain" }
            } }),
            ),
        ];
        let pointer = |id: &str, key: &str| format!("/paths/~1{id}/post/requestBody/content/{key}");
        let unsendable = |id: &str, message: &str| {
            warning(
                CODE_MULTIPART_BODY_UNSENDABLE,
                &pointer(id, "multipart~1mixed"),
                &format!(
                    "request body media 'multipart/mixed' is encoded by position but {message}"
                ),
            )
        };
        let form = |id: &str, message: &str| {
            warning(
                CODE_MULTIPART_BODY_UNSENDABLE,
                &pointer(id, "multipart~1form-data"),
                &format!(
                    "request body media 'multipart/form-data' is encoded by position but {message}"
                ),
            )
        };
        let mut expected = vec![
            form(
                "callerNothing",
                "part 0 takes its name from a member the caller supplies, and that member admits no value, and every body needs part 0 (one per prefixItems entry, each required here), so every call with this body fails with outcome \"request-encode\"",
            ),
            form(
                "callerNull",
                "part 0 takes its name from a member the caller supplies, and that member's value admits only null, which the client never sends as a part, and every body needs part 0 (a multipart body carries at least one part, per RFC 2046 §5.1.1), so every call with this body fails with outcome \"request-encode\"",
            ),
            unsendable(
                "emptyMin",
                "its schema admits no part, and a multipart body carries at least one part (RFC 2046 §5.1.1), so request validation refuses every call with this body (minItems 1), and without it every call fails with outcome \"request-encode\"",
            ),
            unsendable(
                "falseMaxZero",
                "its schema admits no part, and a multipart body carries at least one part (RFC 2046 §5.1.1), so every call with this body fails with outcome \"request-encode\"",
            ),
            unsendable(
                "nullAndNever",
                "part 1 admits only null, which the client never sends as a part, and every body needs part 1 (one per prefixItems entry, each required here), while no body the client can send satisfies its schema: part 0 admits no value and every body needs it (one per prefixItems entry, each required here), so request validation refuses every call with this body, and without it every call fails with outcome \"request-encode\"",
            ),
            unsendable(
                "nullJson",
                "part 0 admits only null, which the client never sends as a part, and every body needs part 0 (one per prefixItems entry, each required here), so every call with this body fails with outcome \"request-encode\"",
            ),
            unsendable(
                "nullRest",
                "part 0 admits only null, which the client never sends as a part, and every body needs part 0 (a multipart body carries at least one part, per RFC 2046 §5.1.1), so every call with this body fails with outcome \"request-encode\"",
            ),
            unsendable(
                "nullRestFar",
                "part 1 admits only null, which the client never sends as a part, and every body needs part 1 (minItems), so request validation refuses a call with fewer than 12 parts first, and every other call with this body fails with outcome \"request-encode\"",
            ),
            unsendable(
                "nullRestMin",
                "part 1 admits only null, which the client never sends as a part, and every body needs part 1 (minItems), so every call with this body fails with outcome \"request-encode\"",
            ),
            unsendable(
                "nullSlot",
                "part 0 admits only null, which the client never sends as a part, and every body needs part 0 (one per prefixItems entry, each required here), so every call with this body fails with outcome \"request-encode\"",
            ),
            unsendable(
                "nullSlotCount",
                "part 0 admits only null, which the client never sends as a part, and every body needs part 0 (one per prefixItems entry, each required here), while no body the client can send satisfies its schema: it needs at least 2 parts (one per prefixItems entry, each required here) and takes at most 1 (maxItems), so request validation refuses every call with this body, and without it every call fails with outcome \"request-encode\"",
            ),
            unsendable(
                "nullSlotFarMax",
                "part 1 admits only null, which the client never sends as a part, and every body needs part 1 (minItems), so request validation refuses a call with fewer than 10 or more than 20 parts first, and every other call with this body fails with outcome \"request-encode\"",
            ),
            unsendable(
                "nullSlotMax",
                "part 0 admits only null, which the client never sends as a part, and every body needs part 0 (one per prefixItems entry, each required here), so request validation refuses a call with more than 3 parts first, and every other call with this body fails with outcome \"request-encode\"",
            ),
            unsendable(
                "nullSlotMaxOne",
                "part 0 admits only null, which the client never sends as a part, and every body needs part 0 (one per prefixItems entry, each required here), so request validation refuses a call with more than 1 part first, and every other call with this body fails with outcome \"request-encode\"",
            ),
            unsendable(
                "uniqueNull",
                "part 0 admits only null, which the client never sends as a part, and every body needs part 0 (minItems), so request validation refuses a call whose parts fail uniqueItems first, and every other call with this body fails with outcome \"request-encode\"",
            ),
            unsendable(
                "containsNull",
                "part 0 admits only null, which the client never sends as a part, and every body needs part 0 (one per prefixItems entry, each required here), so request validation refuses a call whose parts fail contains first, and every other call with this body fails with outcome \"request-encode\"",
            ),
            unsendable(
                "comparedMax",
                "part 0 admits only null, which the client never sends as a part, and every body needs part 0 (one per prefixItems entry, each required here), so request validation refuses a call with more than 3 parts or whose parts fail uniqueItems or contains first, and every other call with this body fails with outcome \"request-encode\"",
            ),
            unsendable(
                "nullUnsendable",
                "part 0 admits only null, which the client never sends as a part, and every body needs part 0 (minItems), while no body the client can send satisfies its schema: it needs at least 2 parts (minItems), and the client sends at most 1, since no itemEncoding describes a later part, so request validation refuses every call with this body, and without it every call fails with outcome \"request-encode\"",
            ),
        ];
        expected.sort_by(|left, right| left.2.cmp(&right.2));
        assert_eq!(
            inhabitance_warnings(&operation_document(&operations)),
            expected
        );
    }

    #[test]
    fn a_positional_request_body_no_body_the_client_can_send_satisfies_warns_that_validation_refuses_every_call()
     {
        let operations = [
            (
                "closedMinOver",
                mixed(
                    json!({ "type": "array", "prefixItems": [{ "type": "string" }, { "type": "string" }], "items": false, "minItems": 3 }),
                ),
            ),
            (
                "minOverMax",
                mixed(
                    json!({ "type": "array", "items": { "type": "string" }, "minItems": 4, "maxItems": 2 }),
                ),
            ),
            (
                "maxZero",
                mixed(json!({ "type": "array", "items": { "type": "string" }, "maxItems": 0 })),
            ),
            (
                "maxUnderRequired",
                mixed(
                    json!({ "type": "array", "prefixItems": [{ "type": "string" }, { "type": "string" }, { "type": "string" }], "maxItems": 2 }),
                ),
            ),
            // Both caps apply, and the lower one is named.
            (
                "closedUnderMax",
                mixed(
                    json!({ "type": "array", "prefixItems": [{ "type": "string" }], "items": false, "minItems": 3, "maxItems": 2 }),
                ),
            ),
            (
                "neverSlot",
                mixed(json!({ "type": "array", "prefixItems": [false, { "type": "string" }] })),
            ),
            // `items` absent without `itemEncoding`: the schema admits a second part, which the client never sends.
            (
                "unsendable",
                mixed(
                    json!({ "type": "array", "prefixItems": [{ "type": "string" }], "minItems": 2 }),
                ),
            ),
            // A slot admitting no value that no body needs, and a count the slots meet.
            (
                "optionalNever",
                json!({ "multipart/mixed": {
                "schema": { "type": "array", "prefixItems": [{ "type": "string" }], "items": false },
                "prefixEncoding": [{}]
            } }),
            ),
            (
                "neverRest",
                mixed(
                    json!({ "type": "array", "prefixItems": [{ "type": "string" }], "items": { "not": {} } }),
                ),
            ),
        ];
        let lead = |id: &str, reason: &str| {
            warning(
                CODE_POSITIONAL_BODY_UNSATISFIABLE,
                &format!("/paths/~1{id}/post/requestBody/content/multipart~1mixed"),
                &format!(
                    "request body media 'multipart/mixed' is encoded by position but no body the client can send satisfies its schema: {reason}, so request validation refuses every call with this body, and without it the call sends parts its schema refuses"
                ),
            )
        };
        let mut expected = vec![
            lead(
                "closedMinOver",
                "it needs at least 3 parts (minItems) and takes at most 2 (its prefixItems with no later item admitted)",
            ),
            lead(
                "closedUnderMax",
                "it needs at least 3 parts (minItems) and takes at most 1 (its prefixItems with no later item admitted)",
            ),
            lead(
                "maxUnderRequired",
                "it needs at least 3 parts (one per prefixItems entry, each required here) and takes at most 2 (maxItems)",
            ),
            lead(
                "maxZero",
                "it needs at least 1 part (a multipart body carries at least one part, per RFC 2046 §5.1.1) and takes at most 0 (maxItems)",
            ),
            lead(
                "minOverMax",
                "it needs at least 4 parts (minItems) and takes at most 2 (maxItems)",
            ),
            lead(
                "neverSlot",
                "part 0 admits no value and every body needs it (one per prefixItems entry, each required here)",
            ),
            lead(
                "unsendable",
                "it needs at least 2 parts (minItems), and the client sends at most 1, since no itemEncoding describes a later part",
            ),
        ];
        expected.sort_by(|left, right| left.2.cmp(&right.2));
        assert_eq!(
            inhabitance_warnings(&operation_document(&operations)),
            expected
        );
    }

    #[test]
    fn a_streamed_multipart_request_body_whose_item_admits_only_null_or_no_value_fails_every_call()
    {
        let operations = [
            (
                "text",
                json!({ "multipart/mixed": { "itemSchema": { "type": "null" } } }),
            ),
            (
                "json",
                json!({ "multipart/mixed": {
                "itemSchema": { "type": "null" },
                "itemEncoding": { "contentType": "application/json" }
            } }),
            ),
            (
                "named",
                json!({ "multipart/form-data": {
                "itemSchema": { "type": "object", "properties": { "note": { "type": "null" } } }
            } }),
            ),
            (
                "caller",
                json!({ "multipart/form-data": {
                "itemSchema": { "type": "object", "additionalProperties": { "type": "null" }, "maxProperties": 1 }
            } }),
            ),
            (
                "callerNothing",
                json!({ "multipart/form-data": {
                "itemSchema": { "type": "object", "additionalProperties": { "not": {} }, "maxProperties": 1 }
            } }),
            ),
            // Streamed parts are not validated, so an item admitting no value without being `false` leaves no part to send either.
            (
                "nothing",
                json!({ "multipart/mixed": { "itemSchema": { "allOf": [false] } } }),
            ),
            (
                "namedNothing",
                json!({ "multipart/form-data": {
                "itemSchema": { "type": "object", "properties": { "note": { "allOf": [false] } } }
            } }),
            ),
            // Carried as bytes, and admitting a string as well.
            (
                "constNull",
                json!({ "multipart/mixed": { "itemSchema": { "const": null } } }),
            ),
            (
                "nullable",
                json!({ "multipart/mixed": { "itemSchema": { "type": ["string", "null"] } } }),
            ),
        ];
        let message = |id: &str, key: &str, media: &str, subject: &str| {
            warning(
                CODE_MULTIPART_BODY_UNSENDABLE,
                &format!("/paths/~1{id}/post/requestBody/content/{key}"),
                &format!(
                    "request body media '{media}' streams its parts by itemSchema but {subject}, and a multipart body carries at least one part (RFC 2046 §5.1.1), so every call with this body fails with outcome \"network\" once its stream is read"
                ),
            )
        };
        assert_eq!(
            inhabitance_warnings(&operation_document(&operations)),
            [
                message(
                    "caller",
                    "multipart~1form-data",
                    "multipart/form-data",
                    "the member each item names its part by admits only null, which the client never sends as a part"
                ),
                message(
                    "callerNothing",
                    "multipart~1form-data",
                    "multipart/form-data",
                    "the member each item names its part by admits no value"
                ),
                message(
                    "json",
                    "multipart~1mixed",
                    "multipart/mixed",
                    "its item schema admits only null, which the client never sends as a part"
                ),
                message(
                    "named",
                    "multipart~1form-data",
                    "multipart/form-data",
                    "the part 'note' its items carry admits only null, which the client never sends as a part"
                ),
                message(
                    "namedNothing",
                    "multipart~1form-data",
                    "multipart/form-data",
                    "the part 'note' its items carry admits no value"
                ),
                message(
                    "nothing",
                    "multipart~1mixed",
                    "multipart/mixed",
                    "its item schema admits no value"
                ),
                message(
                    "text",
                    "multipart~1mixed",
                    "multipart/mixed",
                    "its item schema admits only null, which the client never sends as a part"
                ),
            ]
        );
    }

    #[test]
    fn a_nested_multipart_request_part_that_no_call_can_send_warns_for_the_calls_that_send_it() {
        let nested = |schema: Value, nested: Value| {
            json!({ "multipart/mixed": {
                "schema": { "type": "array", "prefixItems": [{ "type": "string" }, schema] },
                "prefixEncoding": [{}, nested]
            } })
        };
        let mixed_nested = json!({ "contentType": "multipart/mixed", "prefixEncoding": [{}] });
        let operations = [
            (
                "nestedNull",
                nested(
                    json!({ "type": "array", "prefixItems": [{ "type": "null" }] }),
                    mixed_nested.clone(),
                ),
            ),
            (
                "nestedNone",
                nested(
                    json!({ "type": "array", "items": false, "minItems": 1 }),
                    mixed_nested.clone(),
                ),
            ),
            (
                "nestedMinOver",
                nested(
                    json!({ "type": "array", "prefixItems": [{ "type": "string" }], "items": false, "minItems": 2 }),
                    mixed_nested.clone(),
                ),
            ),
            (
                "nestedNever",
                nested(
                    json!({ "type": "array", "prefixItems": [false] }),
                    mixed_nested.clone(),
                ),
            ),
            // Array-modelled form data names its part after the item's property; named form data requires its property.
            (
                "nestedArrayForm",
                nested(
                    json!({ "type": "array", "prefixItems": [{ "type": "object", "properties": { "a": { "type": "null" } } }] }),
                    json!({ "contentType": "multipart/form-data", "prefixEncoding": [{}] }),
                ),
            ),
            (
                "nestedNamed",
                nested(
                    json!({ "type": "object", "required": ["a"], "properties": { "a": { "type": "null" }, "b": { "type": "string" } } }),
                    json!({ "contentType": "multipart/form-data", "encoding": { "b": {} } }),
                ),
            ),
            (
                "nestedNamedOptional",
                nested(
                    json!({ "type": "object", "properties": { "a": { "type": "null" } } }),
                    json!({ "contentType": "multipart/form-data", "encoding": { "a": {} } }),
                ),
            ),
            // An optional outer slot: only the calls that send it fail.
            (
                "optionalOuter",
                json!({ "multipart/mixed": {
                "schema": { "type": "array", "prefixItems": [{ "type": "string" }], "items": { "type": "array", "prefixItems": [{ "type": "null" }] } },
                "itemEncoding": mixed_nested.clone()
            } }),
            ),
            (
                "nestedNullable",
                nested(
                    json!({ "type": "array", "prefixItems": [{ "type": ["string", "null"] }] }),
                    mixed_nested,
                ),
            ),
        ];
        let at = |id: &str, encoding: &str| {
            format!("/paths/~1{id}/post/requestBody/content/multipart~1mixed/{encoding}")
        };
        let mut expected = vec![
            warning(
                CODE_MULTIPART_BODY_UNSENDABLE,
                &at("nestedArrayForm", "prefixEncoding/1"),
                "the nested 'multipart/form-data' body of multipart part 1 is encoded by position but part 0 admits only null, which the client never sends as a part, and every nested body needs part 0 (one per prefixItems entry, each required here), so every call that sends part 1 fails with outcome \"request-encode\"",
            ),
            warning(
                CODE_MULTIPART_BODY_UNSENDABLE,
                &at("nestedNamed", "prefixEncoding/1"),
                "the nested 'multipart/form-data' body of multipart part 1 requires part 'a', whose value admits only null, which the client never sends as a part, so every call that sends part 1 fails with outcome \"request-encode\"",
            ),
            warning(
                CODE_MULTIPART_BODY_UNSENDABLE,
                &at("nestedNone", "prefixEncoding/1"),
                "the nested 'multipart/mixed' body of multipart part 1 is encoded by position but its schema admits no part, and a multipart body carries at least one part (RFC 2046 §5.1.1), so every call that sends part 1 fails with outcome \"request-encode\"",
            ),
            warning(
                CODE_MULTIPART_BODY_UNSENDABLE,
                &at("nestedNull", "prefixEncoding/1"),
                "the nested 'multipart/mixed' body of multipart part 1 is encoded by position but part 0 admits only null, which the client never sends as a part, and every nested body needs part 0 (one per prefixItems entry, each required here), so every call that sends part 1 fails with outcome \"request-encode\"",
            ),
            warning(
                CODE_POSITIONAL_BODY_UNSATISFIABLE,
                &at("nestedMinOver", "prefixEncoding/1"),
                "the nested 'multipart/mixed' body of multipart part 1 is encoded by position but no body the client can send satisfies its schema: it needs at least 2 parts (minItems) and takes at most 1 (its prefixItems with no later item admitted), and nested parts are not validated, so every call that sends part 1 sends a nested body its schema refuses",
            ),
            warning(
                CODE_POSITIONAL_BODY_UNSATISFIABLE,
                &at("nestedNever", "prefixEncoding/1"),
                "the nested 'multipart/mixed' body of multipart part 1 is encoded by position but no body the client can send satisfies its schema: part 0 admits no value and every body needs it (one per prefixItems entry, each required here), and nested parts are not validated, so every call that sends part 1 sends a nested body its schema refuses",
            ),
            warning(
                CODE_MULTIPART_BODY_UNSENDABLE,
                &at("optionalOuter", "itemEncoding"),
                "the nested 'multipart/mixed' body of multipart part 1 is encoded by position but part 0 admits only null, which the client never sends as a part, and every nested body needs part 0 (one per prefixItems entry, each required here), so every call that sends part 1 fails with outcome \"request-encode\"",
            ),
        ];
        expected.sort_by(|left, right| left.2.cmp(&right.2));
        assert_eq!(
            inhabitance_warnings(&operation_document(&operations)),
            expected
        );
    }

    #[test]
    fn a_multipart_json_key_planned_as_one_json_value_gets_no_positional_body_warning() {
        // A `+json` key is sent as one JSON value, so neither a slot admitting only null nor a count no array meets stops a call from being sent; the same schemas under `multipart/mixed` frame parts and warn, and a `+json` stream is framed part by part.
        let null_slot =
            json!({ "type": "array", "prefixItems": [{ "type": "null" }, { "type": "string" }] });
        let count =
            json!({ "type": "array", "items": { "type": "string" }, "minItems": 4, "maxItems": 2 });
        let text = json!({ "contentType": "text/plain" });
        let operations = [
            (
                "jsonNull",
                json!({ "multipart/mixed+json": { "schema": null_slot, "prefixEncoding": [text, text] } }),
            ),
            (
                "jsonCount",
                json!({ "multipart/mixed+json": { "schema": count, "itemEncoding": text } }),
            ),
            (
                "jsonNullRanged",
                json!({
                    "multipart/mixed+json": { "schema": null_slot, "prefixEncoding": [text, text] },
                    "*/*": { "schema": { "type": "string", "format": "binary" } }
                }),
            ),
            (
                "mixedNull",
                json!({ "multipart/mixed": { "schema": null_slot, "prefixEncoding": [text, text] } }),
            ),
            (
                "mixedCount",
                json!({ "multipart/mixed": { "schema": count, "itemEncoding": text } }),
            ),
            (
                "jsonStream",
                json!({ "multipart/mixed+json": { "itemSchema": { "type": "null" }, "itemEncoding": text } }),
            ),
        ];
        let at = |id: &str, media: &str| format!("/paths/~1{id}/post/requestBody/content/{media}");
        assert_eq!(
            inhabitance_warnings(&operation_document(&operations)),
            vec![
                warning(
                    CODE_MULTIPART_BODY_UNSENDABLE,
                    &at("jsonStream", "multipart~1mixed+json"),
                    "request body media 'multipart/mixed+json' streams its parts by itemSchema but its item schema admits only null, which the client never sends as a part, and a multipart body carries at least one part (RFC 2046 §5.1.1), so every call with this body fails with outcome \"network\" once its stream is read",
                ),
                warning(
                    CODE_POSITIONAL_BODY_UNSATISFIABLE,
                    &at("mixedCount", "multipart~1mixed"),
                    "request body media 'multipart/mixed' is encoded by position but no body the client can send satisfies its schema: it needs at least 4 parts (minItems) and takes at most 2 (maxItems), so request validation refuses every call with this body, and without it the call sends parts its schema refuses",
                ),
                warning(
                    CODE_MULTIPART_BODY_UNSENDABLE,
                    &at("mixedNull", "multipart~1mixed"),
                    "request body media 'multipart/mixed' is encoded by position but part 0 admits only null, which the client never sends as a part, and every body needs part 0 (one per prefixItems entry, each required here), so every call with this body fails with outcome \"request-encode\"",
                ),
            ]
        );
    }

    #[test]
    fn a_body_planned_as_anything_but_multipart_parts_gets_no_nested_body_warning() {
        // A `+json` key is sent as one JSON value, and a body marked `x-oasts-streaming` as the caller's byte stream, so a nested body under one of its parts is never framed either; the same parts under a key that frames them warn.
        // A by-name `encoding` on a `+json` key is ignored before it is planned (OASTS2126), so its nested bodies are never diagnosed.
        let text = json!({ "contentType": "text/plain" });
        let null_slot = json!({ "type": "array", "prefixItems": [{ "type": "null" }] });
        let count =
            json!({ "type": "array", "items": { "type": "string" }, "minItems": 4, "maxItems": 2 });
        let null_form = json!({ "type": "object", "required": ["a"], "properties": { "a": { "type": "null" } } });
        let positional = |media: &str| {
            json!({ media: {
                "schema": { "type": "array", "prefixItems": [null_slot, count, null_form] },
                "prefixEncoding": [
                    { "contentType": "multipart/mixed", "prefixEncoding": [text] },
                    { "contentType": "multipart/mixed", "itemEncoding": text },
                    { "contentType": "multipart/form-data", "encoding": { "a": {} } }
                ]
            } })
        };
        let named = |media: &str| {
            json!({ media: {
                "schema": {
                    "type": "object",
                    "required": ["n", "f"],
                    "properties": {
                        "n": null_slot,
                        "f": null_form
                    }
                },
                "encoding": {
                    "n": { "contentType": "multipart/mixed", "prefixEncoding": [text] },
                    "f": { "contentType": "multipart/form-data", "encoding": { "a": {} } }
                }
            } })
        };
        let marked = |mut content: Value, media: &str| {
            content[media]["x-oasts-streaming"] = json!(true);
            content
        };
        let operations = [
            ("jsonPositional", positional("multipart/mixed+json")),
            ("jsonFormPositional", positional("multipart/form-data+json")),
            (
                "markedPositional",
                marked(positional("multipart/mixed"), "multipart/mixed"),
            ),
            (
                "markedNamed",
                marked(named("multipart/form-data"), "multipart/form-data"),
            ),
            ("jsonNamed", named("multipart/form-data+json")),
            ("mixedPositional", positional("multipart/mixed")),
            ("formNamed", named("multipart/form-data")),
            (
                "jsonStream",
                json!({ "multipart/mixed+json": { "itemSchema": { "type": "null" }, "itemEncoding": text } }),
            ),
        ];
        let at = |id: &str, rest: &str| format!("/paths/~1{id}/post/requestBody/content/{rest}");
        assert_eq!(
            inhabitance_warnings(&operation_document(&operations)),
            vec![
                warning(
                    CODE_MULTIPART_BODY_UNSENDABLE,
                    &at("formNamed", "multipart~1form-data/encoding/f"),
                    "the nested 'multipart/form-data' body of multipart part 'f' requires part 'a', whose value admits only null, which the client never sends as a part, so every call that sends part 'f' fails with outcome \"request-encode\"",
                ),
                warning(
                    CODE_MULTIPART_BODY_UNSENDABLE,
                    &at("formNamed", "multipart~1form-data/encoding/n"),
                    "the nested 'multipart/mixed' body of multipart part 'n' is encoded by position but part 0 admits only null, which the client never sends as a part, and every nested body needs part 0 (one per prefixItems entry, each required here), so every call that sends part 'n' fails with outcome \"request-encode\"",
                ),
                warning(
                    CODE_MULTIPART_BODY_UNSENDABLE,
                    &at("jsonStream", "multipart~1mixed+json"),
                    "request body media 'multipart/mixed+json' streams its parts by itemSchema but its item schema admits only null, which the client never sends as a part, and a multipart body carries at least one part (RFC 2046 §5.1.1), so every call with this body fails with outcome \"network\" once its stream is read",
                ),
                warning(
                    CODE_MULTIPART_BODY_UNSENDABLE,
                    &at("mixedPositional", "multipart~1mixed/prefixEncoding/0"),
                    "the nested 'multipart/mixed' body of multipart part 0 is encoded by position but part 0 admits only null, which the client never sends as a part, and every nested body needs part 0 (one per prefixItems entry, each required here), so every call that sends part 0 fails with outcome \"request-encode\"",
                ),
                warning(
                    CODE_POSITIONAL_BODY_UNSATISFIABLE,
                    &at("mixedPositional", "multipart~1mixed/prefixEncoding/1"),
                    "the nested 'multipart/mixed' body of multipart part 1 is encoded by position but no body the client can send satisfies its schema: it needs at least 4 parts (minItems) and takes at most 2 (maxItems), and nested parts are not validated, so every call that sends part 1 sends a nested body its schema refuses",
                ),
                warning(
                    CODE_MULTIPART_BODY_UNSENDABLE,
                    &at("mixedPositional", "multipart~1mixed/prefixEncoding/2"),
                    "the nested 'multipart/form-data' body of multipart part 2 requires part 'a', whose value admits only null, which the client never sends as a part, so every call that sends part 2 fails with outcome \"request-encode\"",
                ),
            ]
        );
    }

    #[test]
    fn a_range_text_sets_the_outcomes_off_from_the_schema_reason_with_a_semicolon() {
        // A reason may run on with its own "and" and "since" clauses, so the outcomes beside a range follow a semicolon, whatever the reason says.
        let text = json!({ "contentType": "text/plain" });
        let ranged = |content: Value| {
            let mut content = content;
            content["*/*"] = json!({ "schema": { "type": "string", "format": "binary" } });
            content
        };
        let operations = [
            (
                "unsendable",
                ranged(json!({ "multipart/mixed": {
                    "schema": { "type": "array", "prefixItems": [{ "type": "string" }], "minItems": 3 },
                    "prefixEncoding": [text]
                } })),
            ),
            (
                "nullSlot",
                ranged(json!({ "multipart/mixed": {
                    "schema": { "type": "array", "prefixItems": [{ "type": "null" }, { "type": "string" }] },
                    "prefixEncoding": [text, text]
                } })),
            ),
            (
                "named",
                ranged(json!({ "multipart/form-data": {
                    "schema": { "type": "object", "required": ["a"], "properties": { "a": { "type": "null" } } }
                } })),
            ),
        ];
        let at = |id: &str, media: &str| format!("/paths/~1{id}/post/requestBody/content/{media}");
        assert_eq!(
            inhabitance_warnings(&operation_document(&operations)),
            vec![
                warning(
                    CODE_MULTIPART_BODY_UNSENDABLE,
                    &at("named", "multipart~1form-data"),
                    "request body media 'multipart/form-data' requires part 'a', whose value admits only null, which the client never sends as a part; every call that selects this media type with a payload of its type fails with outcome \"request-encode\", and since the call's contentType is typed string beside a media range, a payload typed for another of the request body's media types fails with outcome \"request-encode\" unless it is an object other than an array, in which case it may be sent",
                ),
                warning(
                    CODE_MULTIPART_BODY_UNSENDABLE,
                    &at("nullSlot", "multipart~1mixed"),
                    "request body media 'multipart/mixed' is encoded by position but part 0 admits only null, which the client never sends as a part, and every body needs part 0 (one per prefixItems entry, each required here); every call that selects this media type with a payload of its type fails with outcome \"request-encode\", and since the call's contentType is typed string beside a media range, a payload typed for another of the request body's media types fails with outcome \"request-encode\" unless it is an array, in which case it may be sent",
                ),
                warning(
                    CODE_POSITIONAL_BODY_UNSATISFIABLE,
                    &at("unsendable", "multipart~1mixed"),
                    "request body media 'multipart/mixed' is encoded by position but no body the client can send satisfies its schema: it needs at least 3 parts (minItems), and the client sends at most 1, since no itemEncoding describes a later part; request validation does not check this media type beside a media range, so every call that selects it with a payload of its type sends parts its schema refuses, and since the call's contentType is typed string there, a payload typed for another of the request body's media types fails with outcome \"request-encode\" unless it is an array, in which case it may be sent",
                ),
            ]
        );
    }

    #[test]
    fn a_nested_body_or_a_stream_beside_a_media_range_warns_with_what_another_media_types_payload_does()
     {
        // Beside a media range every `contentType` is typed `string`, so a call can pass another media type's payload, which the encoder may send when it has the shape the top-level body's parts are read from: an array by position, an object by name, a `ReadableStream` or an iterable for a stream.
        // Beside `application/json` alone the payload is the media type's own, and the warnings name only what it does; a nested body no array satisfies is refused whatever the payload, so its OASTS5121 is the same beside a range.
        let text = json!({ "contentType": "text/plain" });
        let null_slot = json!({ "type": "array", "prefixItems": [{ "type": "null" }] });
        let null_form = json!({ "type": "object", "required": ["a"], "properties": { "a": { "type": "null" } } });
        let count =
            json!({ "type": "array", "items": { "type": "string" }, "minItems": 4, "maxItems": 2 });
        let positional = json!({ "multipart/mixed": {
            "schema": { "type": "array", "prefixItems": [null_slot, null_form, count] },
            "prefixEncoding": [
                { "contentType": "multipart/mixed", "prefixEncoding": [text] },
                { "contentType": "multipart/form-data", "encoding": { "a": {} } },
                { "contentType": "multipart/mixed", "itemEncoding": text }
            ]
        } });
        let named = json!({ "multipart/form-data": {
            "schema": {
                "type": "object",
                "required": ["n", "f"],
                "properties": { "n": null_slot, "f": null_form }
            },
            "encoding": {
                "n": { "contentType": "multipart/mixed", "prefixEncoding": [text] },
                "f": { "contentType": "multipart/form-data", "encoding": { "a": {} } }
            }
        } });
        // The deeper nested body sits at index 0 of a body every part from index 1 on carries, so a call can send top-level part 0 without it.
        let deep_rest = json!({ "multipart/mixed": {
            "schema": { "type": "array", "prefixItems": [{ "type": "string" }], "items": { "type": "array", "prefixItems": [null_slot] } },
            "prefixEncoding": [text],
            "itemEncoding": {
                "contentType": "multipart/mixed",
                "prefixEncoding": [{ "contentType": "multipart/mixed", "prefixEncoding": [text] }]
            }
        } });
        let stream = json!({ "multipart/mixed": { "itemSchema": { "type": "null" }, "itemEncoding": text } });
        let never = json!({ "multipart/mixed": { "itemSchema": false } });
        let json_stream = json!({ "multipart/mixed+json": { "itemSchema": { "type": "null" }, "itemEncoding": text } });
        let form_stream = json!({ "multipart/form-data": {
            "itemSchema": { "type": "object", "properties": { "a": { "type": "null" } } }
        } });
        let beside = |content: &Value, range: bool| {
            let mut content = content.clone();
            content["application/json"] = json!({ "schema": { "type": "array" } });
            if range {
                content["*/*"] = json!({ "schema": { "type": "string", "format": "binary" } });
            }
            content
        };
        let operations = [
            ("deepRestRange", beside(&deep_rest, true)),
            ("positionalJson", beside(&positional, false)),
            ("positionalRange", beside(&positional, true)),
            ("namedJson", beside(&named, false)),
            ("namedRange", beside(&named, true)),
            ("streamJson", beside(&stream, false)),
            ("streamRange", beside(&stream, true)),
            ("neverRange", beside(&never, true)),
            ("jsonStreamRange", beside(&json_stream, true)),
            ("formStreamRange", beside(&form_stream, true)),
        ];
        let at = |id: &str, rest: &str| format!("/paths/~1{id}/post/requestBody/content/{rest}");
        assert_eq!(
            inhabitance_warnings(&operation_document(&operations)),
            vec![
                warning(
                    CODE_MULTIPART_BODY_UNSENDABLE,
                    &at(
                        "deepRestRange",
                        "multipart~1mixed/itemEncoding/prefixEncoding/0"
                    ),
                    "the nested 'multipart/mixed' body of multipart part 0 is encoded by position but part 0 admits only null, which the client never sends as a part, and every nested body needs part 0 (one per prefixItems entry, each required here); every call that selects request body media 'multipart/mixed' with a payload of its type and sends this nested body fails with outcome \"request-encode\", and since the call's contentType is typed string beside a media range, a payload typed for another of the request body's media types fails with outcome \"request-encode\" unless it is an array, in which case it may be sent",
                ),
                warning(
                    CODE_MULTIPART_BODY_UNSENDABLE,
                    &at("formStreamRange", "multipart~1form-data"),
                    "request body media 'multipart/form-data' streams its parts by itemSchema but the part 'a' its items carry admits only null, which the client never sends as a part, and a multipart body carries at least one part (RFC 2046 §5.1.1); every call that selects this media type with a payload of its type fails with outcome \"network\" once its stream is read, and since the call's contentType is typed string beside a media range, a payload typed for another of the request body's media types fails with outcome \"request-encode\" unless it is a ReadableStream, or an iterable or async iterable other than a string, in which case it may be sent",
                ),
                warning(
                    CODE_MULTIPART_BODY_UNSENDABLE,
                    &at("jsonStreamRange", "multipart~1mixed+json"),
                    "request body media 'multipart/mixed+json' streams its parts by itemSchema but its item schema admits only null, which the client never sends as a part, and a multipart body carries at least one part (RFC 2046 §5.1.1); every call that selects this media type with a payload of its type fails with outcome \"network\" once its stream is read, and since the call's contentType is typed string beside a media range, a payload typed for another of the request body's media types fails with outcome \"request-encode\" unless it is a ReadableStream, or an iterable or async iterable other than a string, in which case it may be sent",
                ),
                warning(
                    CODE_MULTIPART_BODY_UNSENDABLE,
                    &at("namedJson", "multipart~1form-data/encoding/f"),
                    "the nested 'multipart/form-data' body of multipart part 'f' requires part 'a', whose value admits only null, which the client never sends as a part, so every call that sends part 'f' fails with outcome \"request-encode\"",
                ),
                warning(
                    CODE_MULTIPART_BODY_UNSENDABLE,
                    &at("namedJson", "multipart~1form-data/encoding/n"),
                    "the nested 'multipart/mixed' body of multipart part 'n' is encoded by position but part 0 admits only null, which the client never sends as a part, and every nested body needs part 0 (one per prefixItems entry, each required here), so every call that sends part 'n' fails with outcome \"request-encode\"",
                ),
                warning(
                    CODE_MULTIPART_BODY_UNSENDABLE,
                    &at("namedRange", "multipart~1form-data/encoding/f"),
                    "the nested 'multipart/form-data' body of multipart part 'f' requires part 'a', whose value admits only null, which the client never sends as a part; every call that selects request body media 'multipart/form-data' with a payload of its type and sends this nested body fails with outcome \"request-encode\", and since the call's contentType is typed string beside a media range, a payload typed for another of the request body's media types fails with outcome \"request-encode\" unless it is an object other than an array, in which case it may be sent",
                ),
                warning(
                    CODE_MULTIPART_BODY_UNSENDABLE,
                    &at("namedRange", "multipart~1form-data/encoding/n"),
                    "the nested 'multipart/mixed' body of multipart part 'n' is encoded by position but part 0 admits only null, which the client never sends as a part, and every nested body needs part 0 (one per prefixItems entry, each required here); every call that selects request body media 'multipart/form-data' with a payload of its type and sends this nested body fails with outcome \"request-encode\", and since the call's contentType is typed string beside a media range, a payload typed for another of the request body's media types fails with outcome \"request-encode\" unless it is an object other than an array, in which case it may be sent",
                ),
                warning(
                    CODE_MULTIPART_BODY_UNSENDABLE,
                    &at("neverRange", "multipart~1mixed"),
                    "request body media 'multipart/mixed' streams its parts by itemSchema but its item schema admits no part, and a multipart body carries at least one part (RFC 2046 §5.1.1); every call that selects this media type with a payload of its type fails with outcome \"network\" once its stream is read, and since the call's contentType is typed string beside a media range, a payload typed for another of the request body's media types fails with outcome \"request-encode\" unless it is a ReadableStream, or an iterable or async iterable other than a string, in which case it may be sent",
                ),
                warning(
                    CODE_MULTIPART_BODY_UNSENDABLE,
                    &at("positionalJson", "multipart~1mixed/prefixEncoding/0"),
                    "the nested 'multipart/mixed' body of multipart part 0 is encoded by position but part 0 admits only null, which the client never sends as a part, and every nested body needs part 0 (one per prefixItems entry, each required here), so every call that sends part 0 fails with outcome \"request-encode\"",
                ),
                warning(
                    CODE_MULTIPART_BODY_UNSENDABLE,
                    &at("positionalJson", "multipart~1mixed/prefixEncoding/1"),
                    "the nested 'multipart/form-data' body of multipart part 1 requires part 'a', whose value admits only null, which the client never sends as a part, so every call that sends part 1 fails with outcome \"request-encode\"",
                ),
                warning(
                    CODE_POSITIONAL_BODY_UNSATISFIABLE,
                    &at("positionalJson", "multipart~1mixed/prefixEncoding/2"),
                    "the nested 'multipart/mixed' body of multipart part 2 is encoded by position but no body the client can send satisfies its schema: it needs at least 4 parts (minItems) and takes at most 2 (maxItems), and nested parts are not validated, so every call that sends part 2 sends a nested body its schema refuses",
                ),
                warning(
                    CODE_MULTIPART_BODY_UNSENDABLE,
                    &at("positionalRange", "multipart~1mixed/prefixEncoding/0"),
                    "the nested 'multipart/mixed' body of multipart part 0 is encoded by position but part 0 admits only null, which the client never sends as a part, and every nested body needs part 0 (one per prefixItems entry, each required here); every call that selects request body media 'multipart/mixed' with a payload of its type and sends this nested body fails with outcome \"request-encode\", and since the call's contentType is typed string beside a media range, a payload typed for another of the request body's media types fails with outcome \"request-encode\" unless it is an array, in which case it may be sent",
                ),
                warning(
                    CODE_MULTIPART_BODY_UNSENDABLE,
                    &at("positionalRange", "multipart~1mixed/prefixEncoding/1"),
                    "the nested 'multipart/form-data' body of multipart part 1 requires part 'a', whose value admits only null, which the client never sends as a part; every call that selects request body media 'multipart/mixed' with a payload of its type and sends this nested body fails with outcome \"request-encode\", and since the call's contentType is typed string beside a media range, a payload typed for another of the request body's media types fails with outcome \"request-encode\" unless it is an array, in which case it may be sent",
                ),
                warning(
                    CODE_POSITIONAL_BODY_UNSATISFIABLE,
                    &at("positionalRange", "multipart~1mixed/prefixEncoding/2"),
                    "the nested 'multipart/mixed' body of multipart part 2 is encoded by position but no body the client can send satisfies its schema: it needs at least 4 parts (minItems) and takes at most 2 (maxItems), and nested parts are not validated, so every call that sends part 2 sends a nested body its schema refuses",
                ),
                warning(
                    CODE_MULTIPART_BODY_UNSENDABLE,
                    &at("streamJson", "multipart~1mixed"),
                    "request body media 'multipart/mixed' streams its parts by itemSchema but its item schema admits only null, which the client never sends as a part, and a multipart body carries at least one part (RFC 2046 §5.1.1), so every call with this body fails with outcome \"network\" once its stream is read",
                ),
                warning(
                    CODE_MULTIPART_BODY_UNSENDABLE,
                    &at("streamRange", "multipart~1mixed"),
                    "request body media 'multipart/mixed' streams its parts by itemSchema but its item schema admits only null, which the client never sends as a part, and a multipart body carries at least one part (RFC 2046 §5.1.1); every call that selects this media type with a payload of its type fails with outcome \"network\" once its stream is read, and since the call's contentType is typed string beside a media range, a payload typed for another of the request body's media types fails with outcome \"request-encode\" unless it is a ReadableStream, or an iterable or async iterable other than a string, in which case it may be sent",
                ),
            ]
        );
    }

    #[test]
    fn only_an_arm_not_planned_as_json_beside_a_media_range_has_its_checks_declared_but_not_called()
    {
        let plan = |content: Value| {
            let (_temp, analyzed, config) = analyzed(
                &operation_document(&[("send", content)]),
                json!({ "authEnforcement": "types", "baseUrl": { "source": "runtime" } }),
            );
            let mut sink = DiagnosticSink::new();
            build_client_model(&analyzed, &config, &mut sink).operations[0]
                .body_plan
                .clone()
                .expect("body plan")
        };
        let array = json!({ "schema": { "type": "array", "items": { "type": "string" } } });
        let binary = json!({ "schema": { "type": "string", "format": "binary" } });
        // A `+json` multipart key is planned as JSON and checked as one value, so a range beside it leaves its checks called.
        let ranged = plan(json!({
            "multipart/mixed": array,
            "multipart/mixed+json": array,
            "application/json": { "schema": { "type": "object" } },
            "*/*": binary
        }));
        let concrete = plan(json!({ "multipart/mixed": array, "image/png": binary }));
        let only = plan(json!({ "multipart/mixed": array }));
        assert_eq!(
            [
                ranged.member_checks("multipart/mixed"),
                ranged.member_checks("multipart/mixed+json"),
                ranged.member_checks("application/json"),
                concrete.member_checks("multipart/mixed"),
                only.member_checks("multipart/mixed"),
            ],
            [
                MemberChecks::Declared,
                MemberChecks::Called,
                MemberChecks::Called,
                MemberChecks::Called,
                MemberChecks::Called,
            ]
        );
    }

    #[test]
    fn a_multipart_arm_beside_a_media_range_warns_without_saying_request_validation_refuses_a_call()
    {
        // Beside `application/json` the client calls a multipart arm's checks; beside a range such as `*/*` or `image/*` it calls none, so a call request validation would refuse is encoded and sent as it is.
        // Beside a range every `contentType` is typed `string`, so a call can also pass another media type's payload, which the encoder may send when it has the shape it reads parts from, whether or not another media type takes that shape (`AnyList`, whose JSON arm takes an array).
        let text = |items: Value| json!({ "type": "array", "prefixItems": items });
        let shapes = [
            (
                "minOverMax",
                mixed(
                    json!({ "type": "array", "items": { "type": "string" }, "minItems": 4, "maxItems": 2 }),
                ),
            ),
            (
                "nullCount",
                mixed(
                    json!({ "type": "array", "prefixItems": [{ "type": "null" }, { "type": "string" }], "maxItems": 1 }),
                ),
            ),
            (
                "nullMinFar",
                mixed(
                    json!({ "type": "array", "prefixItems": [{ "type": "string" }, { "type": "null" }], "items": { "type": "string" }, "minItems": 12 }),
                ),
            ),
            (
                "nullUnique",
                mixed(
                    json!({ "type": "array", "prefixItems": [{ "type": "null" }], "items": { "type": "string" }, "uniqueItems": true }),
                ),
            ),
            (
                "upperNull",
                mixed(text(
                    json!([{ "type": "null", "not": { "const": null } }, { "type": "string" }]),
                )),
            ),
            (
                "emptyMin",
                mixed(json!({ "type": "array", "items": false, "minItems": 1 })),
            ),
            (
                "neverSlot",
                mixed(text(json!([false, { "type": "string" }]))),
            ),
            (
                "namedAlsoNothing",
                json!({ "multipart/form-data": { "schema": { "type": "object", "required": ["a", "b"], "properties": { "a": { "type": "null" }, "b": false } } } }),
            ),
            (
                "namedUpper",
                json!({ "multipart/form-data": { "schema": { "type": "object", "required": ["a"], "properties": { "a": { "type": "null", "not": { "const": null } } } } } }),
            ),
        ];
        let siblings = [
            ("Json", None, "object"),
            ("Any", Some("*/*"), "object"),
            ("AnyList", Some("*/*"), "array"),
            ("Image", Some("image/*"), "object"),
        ];
        let operations = shapes
            .iter()
            .flat_map(|(shape, content)| {
                siblings.iter().map(move |(sibling, range, json_type)| {
                    let mut content = content.clone();
                    content["application/json"] = json!({ "schema": { "type": json_type } });
                    if let Some(range) = range {
                        content[*range] =
                            json!({ "schema": { "type": "string", "format": "binary" } });
                    }
                    (format!("{shape}{sibling}"), content)
                })
            })
            .collect::<Vec<_>>();
        let operations = operations
            .iter()
            .map(|(id, content)| (id.as_str(), content.clone()))
            .collect::<Vec<_>>();
        let mixed_lead = "request body media 'multipart/mixed' is encoded by position but";
        let named_lead = "request body media 'multipart/form-data' requires part 'a',";
        let other = |shape: &str| {
            format!(
                "a payload typed for another of the request body's media types fails with outcome \"request-encode\" unless it is {shape}, in which case it may be sent"
            )
        };
        let range_encode = |shape: &str| {
            format!(
                "; every call that selects this media type with a payload of its type fails with outcome \"request-encode\", and since the call's contentType is typed string beside a media range, {}",
                other(shape)
            )
        };
        let range_refused = format!(
            "; request validation does not check this media type beside a media range, so every call that selects it with a payload of its type sends parts its schema refuses, and since the call's contentType is typed string there, {}",
            other("an array")
        );
        // Each shape's code and message beside `application/json`, then beside a range.
        let messages = [
            (
                "minOverMax",
                CODE_POSITIONAL_BODY_UNSATISFIABLE,
                format!(
                    "{mixed_lead} no body the client can send satisfies its schema: it needs at least 4 parts (minItems) and takes at most 2 (maxItems), so request validation refuses every call with this body, and without it the call sends parts its schema refuses"
                ),
                CODE_POSITIONAL_BODY_UNSATISFIABLE,
                format!(
                    "{mixed_lead} no body the client can send satisfies its schema: it needs at least 4 parts (minItems) and takes at most 2 (maxItems){range_refused}"
                ),
            ),
            (
                "nullCount",
                CODE_MULTIPART_BODY_UNSENDABLE,
                format!(
                    "{mixed_lead} part 0 admits only null, which the client never sends as a part, and every body needs part 0 (one per prefixItems entry, each required here), while no body the client can send satisfies its schema: it needs at least 2 parts (one per prefixItems entry, each required here) and takes at most 1 (maxItems), so request validation refuses every call with this body, and without it every call fails with outcome \"request-encode\""
                ),
                CODE_MULTIPART_BODY_UNSENDABLE,
                format!(
                    "{mixed_lead} part 0 admits only null, which the client never sends as a part, and every body needs part 0 (one per prefixItems entry, each required here){}",
                    range_encode("an array")
                ),
            ),
            (
                "nullMinFar",
                CODE_MULTIPART_BODY_UNSENDABLE,
                format!(
                    "{mixed_lead} part 1 admits only null, which the client never sends as a part, and every body needs part 1 (minItems), so request validation refuses a call with fewer than 12 parts first, and every other call with this body fails with outcome \"request-encode\""
                ),
                CODE_MULTIPART_BODY_UNSENDABLE,
                format!(
                    "{mixed_lead} part 1 admits only null, which the client never sends as a part, and every body needs part 1 (minItems){}",
                    range_encode("an array")
                ),
            ),
            (
                "nullUnique",
                CODE_MULTIPART_BODY_UNSENDABLE,
                format!(
                    "{mixed_lead} part 0 admits only null, which the client never sends as a part, and every body needs part 0 (one per prefixItems entry, each required here), so request validation refuses a call whose parts fail uniqueItems first, and every other call with this body fails with outcome \"request-encode\""
                ),
                CODE_MULTIPART_BODY_UNSENDABLE,
                format!(
                    "{mixed_lead} part 0 admits only null, which the client never sends as a part, and every body needs part 0 (one per prefixItems entry, each required here){}",
                    range_encode("an array")
                ),
            ),
            (
                "upperNull",
                CODE_MULTIPART_BODY_UNSENDABLE,
                format!(
                    "{mixed_lead} part 0 admits no value other than null, which the client never sends as a part, and every body needs part 0 (one per prefixItems entry, each required here), so every call with this body fails with outcome \"request-validation\" where request validation refuses it first, and otherwise with outcome \"request-encode\""
                ),
                CODE_MULTIPART_BODY_UNSENDABLE,
                format!(
                    "{mixed_lead} part 0 admits no value other than null, which the client never sends as a part, and every body needs part 0 (one per prefixItems entry, each required here){}",
                    range_encode("an array")
                ),
            ),
            (
                "emptyMin",
                CODE_MULTIPART_BODY_UNSENDABLE,
                format!(
                    "{mixed_lead} its schema admits no part, and a multipart body carries at least one part (RFC 2046 §5.1.1), so request validation refuses every call with this body (minItems 1), and without it every call fails with outcome \"request-encode\""
                ),
                CODE_MULTIPART_BODY_UNSENDABLE,
                format!(
                    "{mixed_lead} its schema admits no part, and a multipart body carries at least one part (RFC 2046 §5.1.1){}",
                    range_encode("an array")
                ),
            ),
            (
                "neverSlot",
                CODE_POSITIONAL_BODY_UNSATISFIABLE,
                format!(
                    "{mixed_lead} no body the client can send satisfies its schema: part 0 admits no value and every body needs it (one per prefixItems entry, each required here), so request validation refuses every call with this body, and without it the call sends parts its schema refuses"
                ),
                CODE_MULTIPART_BODY_UNSENDABLE,
                // Unchecked, the slot is typed `never`, so no payload of the media type's own type type-checks.
                format!(
                    "{mixed_lead} part 0 admits no value, and every body needs part 0 (one per prefixItems entry, each required here){}",
                    range_encode("an array")
                ),
            ),
            (
                "namedAlsoNothing",
                CODE_MULTIPART_BODY_UNSENDABLE,
                format!(
                    "{named_lead} whose value admits only null, which the client never sends as a part, and part 'b' admits no value, so request validation refuses every call with this body, and without it every call fails with outcome \"request-encode\""
                ),
                CODE_MULTIPART_BODY_UNSENDABLE,
                format!(
                    "{named_lead} whose value admits only null, which the client never sends as a part{}",
                    range_encode("an object other than an array")
                ),
            ),
            (
                "namedUpper",
                CODE_MULTIPART_BODY_UNSENDABLE,
                format!(
                    "{named_lead} whose schema admits no value other than null, which the client never sends as a part, so every call with this body fails with outcome \"request-validation\" where request validation refuses it first, and otherwise with outcome \"request-encode\""
                ),
                CODE_MULTIPART_BODY_UNSENDABLE,
                format!(
                    "{named_lead} whose schema admits no value other than null, which the client never sends as a part{}",
                    range_encode("an object other than an array")
                ),
            ),
        ];
        let mut expected = messages
            .iter()
            .flat_map(|(shape, called_code, called, declared_code, declared)| {
                let media = if shape.starts_with("named") {
                    "multipart~1form-data"
                } else {
                    "multipart~1mixed"
                };
                siblings.iter().map(move |(sibling, range, _)| {
                    let (code, message) = if range.is_some() {
                        (declared_code, declared)
                    } else {
                        (called_code, called)
                    };
                    warning(
                        code,
                        &format!("/paths/~1{shape}{sibling}/post/requestBody/content/{media}"),
                        message,
                    )
                })
            })
            .collect::<Vec<_>>();
        expected.sort_by(|left, right| left.2.cmp(&right.2));
        assert_eq!(
            inhabitance_warnings(&operation_document(&operations)),
            expected
        );
    }

    #[test]
    fn a_form_data_body_by_name_requiring_a_part_that_admits_only_null_fails_every_call_in_every_version()
     {
        let form = |required: Value, properties: Value| json!({ "multipart/form-data": { "schema": { "type": "object", "required": required, "properties": properties } } });
        let operations = [
            (
                "requiredNull",
                form(
                    json!(["a", "b"]),
                    json!({ "a": { "type": "null" }, "b": { "type": "string" } }),
                ),
            ),
            (
                "alsoNothing",
                form(
                    json!(["a", "b"]),
                    json!({ "a": { "type": "null" }, "b": false }),
                ),
            ),
            // An empty array sends no part, a typeless `const: null` is an upload, an optional part may be left out, and a lone part admitting nothing is typed `never` already.
            (
                "nullItems",
                form(
                    json!(["a"]),
                    json!({ "a": { "type": "array", "items": { "type": "null" } } }),
                ),
            ),
            (
                "constNull",
                form(json!(["a"]), json!({ "a": { "const": null } })),
            ),
            (
                "optionalNull",
                form(json!([]), json!({ "a": { "type": "null" } })),
            ),
            ("onlyNothing", form(json!(["b"]), json!({ "b": false }))),
        ];
        let at = |id: &str| format!("/paths/~1{id}/post/requestBody/content/multipart~1form-data");
        let expected = vec![
            warning(
                CODE_MULTIPART_BODY_UNSENDABLE,
                &at("alsoNothing"),
                "request body media 'multipart/form-data' requires part 'a', whose value admits only null, which the client never sends as a part, and part 'b' admits no value, so request validation refuses every call with this body, and without it every call fails with outcome \"request-encode\"",
            ),
            warning(
                CODE_MULTIPART_BODY_UNSENDABLE,
                &at("requiredNull"),
                "request body media 'multipart/form-data' requires part 'a', whose value admits only null, which the client never sends as a part, so every call with this body fails with outcome \"request-encode\"",
            ),
        ];
        assert_eq!(
            inhabitance_warnings(&operation_document(&operations)),
            expected
        );
        // OpenAPI 3.0 and 3.1 encode the body by name too; 3.0 admits only null through `nullable` with `enum: [null]`.
        let mut earlier = operation_document(&operations[..1]);
        earlier["openapi"] = json!("3.1.0");
        assert_eq!(inhabitance_warnings(&earlier), expected[1..]);
        let mut oldest = operation_document(&[(
            "requiredNull",
            form(
                json!(["a", "b"]),
                json!({ "a": { "type": "string", "nullable": true, "enum": [null] }, "b": { "type": "string" } }),
            ),
        )]);
        oldest["openapi"] = json!("3.0.3");
        assert_eq!(inhabitance_warnings(&oldest), expected[1..]);
    }

    #[test]
    fn a_part_projected_to_null_alone_is_worded_as_admitting_only_null_only_where_its_schema_is_plainly_null()
     {
        // The projection reads neither `not`, `if`, nor `oneOf`'s exclusivity, so a slot it bounds by null may admit nothing, which request validation refuses first; only a schema plainly null, through `$ref` and a single-branch `allOf`, is said to admit only null.
        let bounded = json!({ "type": "null", "not": { "const": null } });
        let slot = |schema: Value| {
            mixed(json!({ "type": "array", "prefixItems": [schema], "items": false }))
        };
        let form = |required: Value, properties: Value| json!({ "multipart/form-data": { "schema": { "type": "object", "required": required, "properties": properties } } });
        let operations = [
            (
                "exactRef",
                slot(json!({ "$ref": "#/components/schemas/Null" })),
            ),
            (
                "exactAllOf",
                slot(json!({ "allOf": [{ "$ref": "#/components/schemas/Null" }] })),
            ),
            ("boundedNot", slot(bounded.clone())),
            (
                "boundedIf",
                slot(json!({ "type": "null", "if": {}, "then": false })),
            ),
            (
                "boundedOneOf",
                slot(json!({ "oneOf": [{ "type": "null" }, { "type": "null" }] })),
            ),
            (
                "boundedRefSibling",
                slot(json!({ "$ref": "#/components/schemas/Null", "not": { "const": null } })),
            ),
            (
                "boundedRefTarget",
                slot(json!({ "$ref": "#/components/schemas/NotNull" })),
            ),
            // The hedged tail covers the calls validation refuses for their count too.
            (
                "boundedMax",
                mixed(
                    json!({ "type": "array", "prefixItems": [bounded.clone()], "items": { "type": "string" }, "maxItems": 3 }),
                ),
            ),
            // A needed bounded slot past a plainly null one still lets validation refuse every call first.
            (
                "boundedLater",
                mixed(
                    json!({ "type": "array", "prefixItems": [{ "type": "null" }, bounded.clone()], "items": false }),
                ),
            ),
            // A caller-named, nested or streamed part is not validated, so its encoder outcome stays.
            (
                "boundedCaller",
                json!({ "multipart/form-data": { "schema": {
                "type": "array",
                "items": { "type": "object", "additionalProperties": bounded.clone(), "maxProperties": 1 }
            } } }),
            ),
            (
                "boundedNested",
                json!({ "multipart/mixed": {
                "schema": { "type": "array", "prefixItems": [{ "type": "string" }, { "type": "array", "prefixItems": [bounded.clone()] }] },
                "prefixEncoding": [{}, { "contentType": "multipart/mixed", "prefixEncoding": [{}] }]
            } }),
            ),
            (
                "boundedStream",
                json!({ "multipart/mixed": { "itemSchema": bounded.clone() } }),
            ),
            (
                "namedExact",
                form(
                    json!(["a"]),
                    json!({ "a": { "$ref": "#/components/schemas/Null" } }),
                ),
            ),
            (
                "namedBounded",
                form(json!(["a"]), json!({ "a": bounded.clone() })),
            ),
            (
                "namedLater",
                form(
                    json!(["a", "b"]),
                    json!({ "a": { "type": "null" }, "b": bounded.clone() }),
                ),
            ),
        ];
        let mut document = operation_document(&operations);
        document["components"] = json!({ "schemas": {
            "Null": { "type": "null" },
            "NotNull": bounded.clone()
        } });
        let at = |id: &str, media: &str| format!("/paths/~1{id}/post/requestBody/content/{media}");
        let mixed_at = |id: &str| at(id, "multipart~1mixed");
        let lead = "request body media 'multipart/mixed' is encoded by position but";
        let needs = "and every body needs part 0 (one per prefixItems entry, each required here)";
        let exact = format!(
            "{lead} part 0 admits only null, which the client never sends as a part, {needs}, so every call with this body fails with outcome \"request-encode\""
        );
        let hedged = "every call with this body fails with outcome \"request-validation\" where request validation refuses it first, and otherwise with outcome \"request-encode\"";
        let bounded_slot = format!(
            "{lead} part 0 admits no value other than null, which the client never sends as a part, {needs}, so {hedged}"
        );
        let unsendable = |pointer: String, message: &str| {
            warning(CODE_MULTIPART_BODY_UNSENDABLE, &pointer, message)
        };
        assert_eq!(
            inhabitance_warnings(&document),
            [
                unsendable(
                    at("boundedCaller", "multipart~1form-data"),
                    "request body media 'multipart/form-data' is encoded by position but part 0 takes its name from a member the caller supplies, and that member's value admits no value other than null, which the client never sends as a part, and every body needs part 0 (a multipart body carries at least one part, per RFC 2046 §5.1.1), so every call with this body fails with outcome \"request-encode\""
                ),
                unsendable(mixed_at("boundedIf"), &bounded_slot),
                unsendable(
                    mixed_at("boundedLater"),
                    &format!(
                        "{lead} part 0 admits only null, which the client never sends as a part, {needs}, so {hedged}"
                    )
                ),
                unsendable(mixed_at("boundedMax"), &bounded_slot),
                unsendable(
                    format!("{}/prefixEncoding/1", mixed_at("boundedNested")),
                    "the nested 'multipart/mixed' body of multipart part 1 is encoded by position but part 0 admits no value other than null, which the client never sends as a part, and every nested body needs part 0 (one per prefixItems entry, each required here), so every call that sends part 1 fails with outcome \"request-encode\""
                ),
                unsendable(mixed_at("boundedNot"), &bounded_slot),
                unsendable(mixed_at("boundedOneOf"), &bounded_slot),
                unsendable(mixed_at("boundedRefSibling"), &bounded_slot),
                unsendable(mixed_at("boundedRefTarget"), &bounded_slot),
                unsendable(
                    mixed_at("boundedStream"),
                    "request body media 'multipart/mixed' streams its parts by itemSchema but its item schema admits no value other than null, which the client never sends as a part, and a multipart body carries at least one part (RFC 2046 §5.1.1), so every call with this body fails with outcome \"network\" once its stream is read"
                ),
                unsendable(mixed_at("exactAllOf"), &exact),
                unsendable(mixed_at("exactRef"), &exact),
                unsendable(
                    at("namedBounded", "multipart~1form-data"),
                    &format!(
                        "request body media 'multipart/form-data' requires part 'a', whose schema admits no value other than null, which the client never sends as a part, so {hedged}"
                    )
                ),
                unsendable(
                    at("namedExact", "multipart~1form-data"),
                    "request body media 'multipart/form-data' requires part 'a', whose value admits only null, which the client never sends as a part, so every call with this body fails with outcome \"request-encode\""
                ),
                unsendable(
                    at("namedLater", "multipart~1form-data"),
                    &format!(
                        "request body media 'multipart/form-data' requires part 'a', whose value admits only null, which the client never sends as a part, so {hedged}"
                    )
                ),
            ]
        );
        // A keyword the validators cannot check, such as `const` before OpenAPI 3.1, leaves the schema not plainly null, and so does a `nullable` wrapper, whose null need not come from what it wraps.
        let mut oldest = operation_document(&[
            (
                "namedRejected",
                form(
                    json!(["a"]),
                    json!({ "a": { "type": "string", "nullable": true, "enum": [null], "const": "x" } }),
                ),
            ),
            (
                "namedWrapped",
                form(
                    json!(["a"]),
                    json!({ "a": { "nullable": true, "allOf": [{ "type": "string", "nullable": true, "enum": [null] }] } }),
                ),
            ),
        ]);
        oldest["openapi"] = json!("3.0.3");
        let bounded_named = format!(
            "request body media 'multipart/form-data' requires part 'a', whose schema admits no value other than null, which the client never sends as a part, so {hedged}"
        );
        assert_eq!(
            inhabitance_warnings(&oldest),
            [
                unsendable(at("namedRejected", "multipart~1form-data"), &bounded_named),
                unsendable(at("namedWrapped", "multipart~1form-data"), &bounded_named),
            ]
        );
        // The client validates no multipart response, so a bounded response part keeps its outcome and takes the same clause.
        let (_, mut diagnostics) = response_plans(&response_document(
            "3.2.0",
            &[(
                "readBounded",
                json!({ "multipart/mixed": { "schema": { "type": "array", "prefixItems": [bounded], "items": false } } }),
            )],
        ));
        diagnostics.retain(|(code, ..)| code == CODE_RESPONSE_BODY_UNSATISFIABLE);
        assert_eq!(
            diagnostics,
            [warning(
                CODE_RESPONSE_BODY_UNSATISFIABLE,
                "/paths/~1readBounded/get/responses/200/content/multipart~1mixed",
                "response '200' media 'multipart/mixed' is decoded by position but no body the client can decode satisfies its schema: part 0 admits no value other than null, which a text part never decodes to, and every body needs part 0 (one per prefixItems entry, each required here), and the client validates no multipart response, so every response under this media fails with outcome \"response-decode\" or resolves with parts its schema refuses",
            )]
        );
    }

    #[test]
    fn a_multipart_response_no_body_the_client_can_decode_satisfies_warns_that_it_fails_or_resolves_refused()
     {
        let positional = |schema: Value| json!({ "multipart/mixed": { "schema": schema } });
        let nested = |schema: Value| {
            json!({ "multipart/mixed": {
                "schema": { "type": "array", "prefixItems": [{ "type": "string" }], "items": schema },
                "itemEncoding": { "contentType": "multipart/mixed", "prefixEncoding": [{}] }
            } })
        };
        let operations = [
            (
                "readControl",
                positional(json!({ "type": "array", "items": false })),
            ),
            (
                "readNullSlot",
                positional(
                    json!({ "type": "array", "prefixItems": [{ "type": "null" }, { "type": "string" }] }),
                ),
            ),
            (
                "readNullRest",
                positional(json!({ "type": "array", "items": { "type": "null" } })),
            ),
            (
                "readClosedMinOver",
                positional(
                    json!({ "type": "array", "prefixItems": [{ "type": "string" }], "items": false, "minItems": 2 }),
                ),
            ),
            (
                "readMaxZero",
                positional(
                    json!({ "type": "array", "items": { "type": "string" }, "maxItems": 0 }),
                ),
            ),
            (
                "readNeverSlot",
                positional(json!({ "type": "array", "prefixItems": [false] })),
            ),
            (
                "readNestedMinOver",
                nested(
                    json!({ "type": "array", "prefixItems": [{ "type": "string" }], "items": false, "minItems": 2 }),
                ),
            ),
            (
                "readNestedNull",
                nested(json!({ "type": "array", "prefixItems": [{ "type": "null" }] })),
            ),
            // A minimum only RFC 2046 sets leaves the body of no part, which decodes to an empty array its schema admits.
            (
                "readNestedNullRest",
                nested(json!({ "type": "array", "items": { "type": "null" } })),
            ),
            (
                "readNestedControl",
                nested(json!({ "type": "array", "items": false })),
            ),
            // A JSON part decodes `null`, a nullable text part decodes its text, and no body needs an optional null-only part.
            (
                "readNullJson",
                json!({ "multipart/mixed": {
                "schema": { "type": "array", "prefixItems": [{ "type": "null" }] },
                "prefixEncoding": [{ "contentType": "application/json" }]
            } }),
            ),
            (
                "readNullable",
                positional(
                    json!({ "type": "array", "prefixItems": [{ "type": ["string", "null"] }] }),
                ),
            ),
            (
                "readOptionalNull",
                json!({ "multipart/mixed": {
                "schema": { "type": "array", "prefixItems": [{ "type": "string" }], "items": { "type": "null" } },
                "prefixEncoding": [{}, {}]
            } }),
            ),
        ];
        let (_, mut diagnostics) = response_plans(&response_document("3.2.0", &operations));
        diagnostics.retain(|(code, ..)| code == CODE_RESPONSE_BODY_UNSATISFIABLE);
        diagnostics.sort_by(|left, right| left.2.cmp(&right.2));
        let at = |id: &str, suffix: &str| {
            format!("/paths/~1{id}/get/responses/200/content/multipart~1mixed{suffix}")
        };
        let mut expected = vec![
            warning(
                CODE_RESPONSE_BODY_UNSATISFIABLE,
                &at("readClosedMinOver", ""),
                "response '200' media 'multipart/mixed' is decoded by position but no body the client can decode satisfies its schema: it needs at least 2 parts (minItems) and takes at most 1 (its prefixItems with no later item admitted), and the client validates no multipart response, so every response under this media fails with outcome \"response-decode\" or resolves with parts its schema refuses",
            ),
            warning(
                CODE_RESPONSE_BODY_UNSATISFIABLE,
                &at("readControl", ""),
                "response '200' media 'multipart/mixed' is decoded by position but its schema admits no part, and the client validates no multipart response, so every response under this media that carries a part fails with outcome \"response-decode\" or resolves with parts its schema refuses",
            ),
            warning(
                CODE_RESPONSE_BODY_UNSATISFIABLE,
                &at("readMaxZero", ""),
                "response '200' media 'multipart/mixed' is decoded by position but no body with a part the client can decode satisfies its schema: it needs at least 1 part (a multipart body carries at least one part, per RFC 2046 §5.1.1) and takes at most 0 (maxItems), and the client validates no multipart response, so every response under this media that carries a part fails with outcome \"response-decode\" or resolves with parts its schema refuses",
            ),
            warning(
                CODE_RESPONSE_BODY_UNSATISFIABLE,
                &at("readNestedControl", "/itemEncoding"),
                "the nested 'multipart/mixed' body of multipart response part 1 is decoded by position but its schema admits no part, and the client validates no multipart response, so every response whose part 1 carries a nested part fails with outcome \"response-decode\" or resolves with a nested body its schema refuses",
            ),
            warning(
                CODE_RESPONSE_BODY_UNSATISFIABLE,
                &at("readNestedMinOver", "/itemEncoding"),
                "the nested 'multipart/mixed' body of multipart response part 1 is decoded by position but no nested body the client can decode satisfies its schema: it needs at least 2 parts (minItems) and takes at most 1 (its prefixItems with no later item admitted), and the client validates no multipart response, so every response that carries part 1 fails with outcome \"response-decode\" or resolves with a nested body its schema refuses",
            ),
            warning(
                CODE_RESPONSE_BODY_UNSATISFIABLE,
                &at("readNestedNull", "/itemEncoding"),
                "the nested 'multipart/mixed' body of multipart response part 1 is decoded by position but no nested body the client can decode satisfies its schema: part 0 admits only null, which a text part never decodes to, and every nested body needs part 0 (one per prefixItems entry, each required here), and the client validates no multipart response, so every response that carries part 1 fails with outcome \"response-decode\" or resolves with a nested body its schema refuses",
            ),
            warning(
                CODE_RESPONSE_BODY_UNSATISFIABLE,
                &at("readNestedNullRest", "/itemEncoding"),
                "the nested 'multipart/mixed' body of multipart response part 1 is decoded by position but no nested body with a part the client can decode satisfies its schema: part 0 admits only null, which a text part never decodes to, and every nested body needs part 0 (a multipart body carries at least one part, per RFC 2046 §5.1.1), and the client validates no multipart response, so every response whose part 1 carries a nested part fails with outcome \"response-decode\" or resolves with a nested body its schema refuses",
            ),
            warning(
                CODE_RESPONSE_BODY_UNSATISFIABLE,
                &at("readNeverSlot", ""),
                "response '200' media 'multipart/mixed' is decoded by position but no body the client can decode satisfies its schema: part 0 admits no value and every body needs it (one per prefixItems entry, each required here), and the client validates no multipart response, so every response under this media fails with outcome \"response-decode\" or resolves with parts its schema refuses",
            ),
            warning(
                CODE_RESPONSE_BODY_UNSATISFIABLE,
                &at("readNullRest", ""),
                "response '200' media 'multipart/mixed' is decoded by position but no body with a part the client can decode satisfies its schema: part 0 admits only null, which a text part never decodes to, and every body needs part 0 (a multipart body carries at least one part, per RFC 2046 §5.1.1), and the client validates no multipart response, so every response under this media that carries a part fails with outcome \"response-decode\" or resolves with parts its schema refuses",
            ),
            warning(
                CODE_RESPONSE_BODY_UNSATISFIABLE,
                &at("readNullSlot", ""),
                "response '200' media 'multipart/mixed' is decoded by position but no body the client can decode satisfies its schema: part 0 admits only null, which a text part never decodes to, and every body needs part 0 (one per prefixItems entry, each required here), and the client validates no multipart response, so every response under this media fails with outcome \"response-decode\" or resolves with parts its schema refuses",
            ),
        ];
        expected.sort_by(|left, right| left.2.cmp(&right.2));
        assert_eq!(diagnostics, expected);
    }

    #[test]
    fn a_streamed_multipart_response_whose_item_no_text_converts_to_warns_that_every_part_fails() {
        let operations = [
            (
                "readStreamNull",
                json!({ "multipart/mixed": { "itemSchema": { "type": "null" } } }),
            ),
            (
                "readStreamFalse",
                json!({ "multipart/mixed": { "itemSchema": false } }),
            ),
            (
                "readStreamNamed",
                json!({ "multipart/form-data": {
                "itemSchema": { "type": "object", "properties": { "note": { "type": "null" } } }
            } }),
            ),
            (
                "readStreamNamedFalse",
                json!({ "multipart/form-data": {
                "itemSchema": { "type": "object", "properties": { "note": false } }
            } }),
            ),
            // A JSON item decodes `null`, or any value under an item admitting none, and a string item decodes its text.
            (
                "readStreamJsonNull",
                json!({ "multipart/mixed": {
                "itemSchema": { "type": "null" },
                "itemEncoding": { "contentType": "application/json" }
            } }),
            ),
            (
                "readStreamJsonFalse",
                json!({ "multipart/mixed": {
                "itemSchema": false,
                "itemEncoding": { "contentType": "application/json" }
            } }),
            ),
            (
                "readStreamString",
                json!({ "multipart/mixed": { "itemSchema": { "type": "string" } } }),
            ),
        ];
        let (_, mut diagnostics) = response_plans(&response_document("3.2.0", &operations));
        diagnostics.retain(|(code, ..)| code == CODE_RESPONSE_BODY_UNSATISFIABLE);
        diagnostics.sort_by(|left, right| left.2.cmp(&right.2));
        let message = |id: &str, key: &str, media: &str, subject: &str| {
            warning(
                CODE_RESPONSE_BODY_UNSATISFIABLE,
                &format!("/paths/~1{id}/get/responses/200/content/{key}"),
                &format!(
                    "response '200' media '{media}' streams its parts by itemSchema but {subject}, so every part a response streams under this media fails decoding and ends the iteration with a SequenceStreamFailure"
                ),
            )
        };
        assert_eq!(
            diagnostics,
            [
                message(
                    "readStreamFalse",
                    "multipart~1mixed",
                    "multipart/mixed",
                    "its item schema admits no value"
                ),
                message(
                    "readStreamNamed",
                    "multipart~1form-data",
                    "multipart/form-data",
                    "the part 'note' its items carry admits only null, which a text part never decodes to"
                ),
                message(
                    "readStreamNamedFalse",
                    "multipart~1form-data",
                    "multipart/form-data",
                    "the part 'note' its items carry admits no value"
                ),
                message(
                    "readStreamNull",
                    "multipart~1mixed",
                    "multipart/mixed",
                    "its item schema admits only null, which a text part never decodes to"
                ),
            ]
        );
    }

    #[test]
    fn a_nested_body_inside_a_streamed_item_gets_no_inhabitance_warning() {
        // Such a body fails only once the stream is read, which the nested warnings do not word.
        let null_nested = json!({ "type": "array", "prefixItems": [{ "type": "null" }] });
        let nesting = json!({ "contentType": "multipart/mixed", "prefixEncoding": [{}] });
        let requests = operation_document(&[
            (
                "mixed",
                json!({ "multipart/mixed": { "itemSchema": null_nested, "itemEncoding": nesting } }),
            ),
            (
                "form",
                json!({ "multipart/form-data": {
                "itemSchema": { "type": "object", "properties": { "a": null_nested } },
                "itemEncoding": nesting
            } }),
            ),
        ]);
        assert_eq!(inhabitance_warnings(&requests), []);
        let responses = response_document(
            "3.2.0",
            &[(
                "read",
                json!({ "multipart/mixed": {
                    "itemSchema": { "type": "array", "prefixItems": [{ "type": "string" }], "items": false, "minItems": 2 },
                    "itemEncoding": nesting
                } }),
            )],
        );
        let (_, diagnostics) = response_plans(&responses);
        assert_eq!(diagnostics, []);
        // The same nested body in a buffered body is reported.
        let buffered = operation_document(&[(
            "mixed",
            json!({ "multipart/mixed": {
                "schema": { "type": "array", "items": null_nested },
                "itemEncoding": nesting
            } }),
        )]);
        assert_eq!(
            inhabitance_warnings(&buffered)
                .into_iter()
                .map(|(code, ..)| code)
                .collect::<Vec<_>>(),
            [CODE_MULTIPART_BODY_UNSENDABLE]
        );
    }

    #[test]
    fn a_streamed_multipart_request_body_is_diagnosed_through_its_one_slot() {
        // OAS 3.2 §4.14.3.1.1: `itemSchema` types every part and `itemEncoding` describes every part, so the stream's one slot is diagnosed as the rest slot of a body encoded by position is.
        let string = || json!({ "type": "string" });
        let document = operation_document(&[
            // OAS 3.2 §4.15.4.8 as a request: neither a missing object schema nor a missing part name is reported.
            (
                "images",
                json!({ "multipart/mixed": {
                    "itemSchema": { "$comment": "A single data image from the device" },
                    "itemEncoding": { "contentType": "image/jpg" }
                } }),
            ),
            (
                "headers",
                json!({ "multipart/mixed": {
                    "itemSchema": string(),
                    "itemEncoding": { "headers": { "Bad Name": { "schema": string() } } }
                } }),
            ),
            (
                "notArray",
                json!({ "multipart/mixed": {
                    "itemSchema": string(),
                    "itemEncoding": { "contentType": "multipart/mixed", "itemEncoding": {} }
                } }),
            ),
            (
                "unframed",
                json!({ "multipart/mixed": {
                    "itemSchema": string(),
                    "itemEncoding": { "contentType": "multipart/related" }
                } }),
            ),
            (
                "boundary",
                json!({ "multipart/mixed; boundary=abc": { "itemSchema": string() } }),
            ),
            (
                "formUnnamed",
                json!({ "multipart/form-data": { "itemSchema": string() } }),
            ),
            (
                "formByName",
                json!({ "multipart/form-data": {
                    "itemSchema": one_property("note", string()),
                    "encoding": { "note": { "contentType": "text/plain" } }
                } }),
            ),
            (
                "formStyled",
                json!({ "multipart/form-data": {
                    "itemSchema": one_property("tags", json!({ "type": "array", "items": string() })),
                    "itemEncoding": { "style": "form", "explode": true }
                } }),
            ),
        ]);
        let (bodies, mut diagnostics) = positional_bodies(&document);
        diagnostics.sort_by(|left, right| left.2.cmp(&right.2));
        // Each part is framed from one of the caller's items, here an upload under the declared media.
        assert!(
            matches!(
                &bodies["images"],
                Some(BodyPlan::MultipartSequence { part, .. })
                    if part.naming == PartNaming::Unnamed && part.value.is_binary_upload() && part.headers.is_empty()
            ),
            "{:#?}",
            bodies["images"]
        );
        // A form-data item that names no part is refused (OASTS5106 below), so its plan is never emitted.
        assert!(
            matches!(bodies["formUnnamed"], Some(BodyPlan::TopLevelBinary { .. })),
            "{:#?}",
            bodies["formUnnamed"]
        );
        let pointer = |id: &str, rest: &str| {
            format!("/paths/~1{id}/post/requestBody/content/multipart~1{rest}")
        };
        let warning = |code: &str, pointer: String, message: &str| {
            (
                code.to_owned(),
                Severity::Warning,
                pointer,
                message.to_owned(),
            )
        };
        assert_eq!(
            diagnostics,
            vec![
                warning(
                    CODE_MULTIPART_BOUNDARY_IGNORED,
                    pointer("boundary", "mixed; boundary=abc"),
                    "request body media 'multipart/mixed;boundary=abc' declares a boundary parameter, which is ignored: the multipart encoder sends the boundary its own bytes use",
                ),
                warning(
                    CODE_ARRAY_FORM_DATA_ENCODING_IGNORED,
                    pointer("formByName", "form-data/encoding/note"),
                    "encoding 'note' on request body media 'multipart/form-data' is ignored: multipart/form-data streamed by itemSchema is encoded part by part, so only itemEncoding applies",
                ),
                warning(
                    CODE_ARRAY_FORM_DATA_ENCODING_IGNORED,
                    pointer("formStyled", "form-data/itemEncoding"),
                    "style, explode and allowReserved on the multipart/form-data part 'tags' are ignored: its value is an array or an object, which a streamed part sends as JSON",
                ),
                (
                    CODE_FORM_SCHEMA_PROPERTIES.to_owned(),
                    Severity::Error,
                    pointer("formUnnamed", "form-data"),
                    "OpenAPI 3.2 multipart/form-data streamed by itemSchema needs its item schema to name each part: an object with exactly one property names it, since the property name of each item populates its part's Content-Disposition name (OpenAPI 3.2 §4.14.5.3), and an item schema that constrains nothing ({}) or an object with no properties, an additionalProperties schema (not true) and maxProperties: 1 lets the caller name it; the itemSchema of request body media 'multipart/form-data' is none of these".to_owned(),
                ),
                warning(
                    CODE_PART_HEADER_NEVER_EMITTED,
                    pointer("headers", "mixed/itemEncoding/headers/Bad Name"),
                    "multipart part header 'Bad Name' is never emitted: its name is not an HTTP field name token (RFC 9110 §5.6.2)",
                ),
                warning(
                    CODE_POSITIONAL_ENCODING_IGNORED,
                    pointer("notArray", "mixed/itemEncoding"),
                    "nested itemEncoding on multipart part streamed by itemSchema is ignored: the value it carries is not an array schema, so its nested parts are not ordered by position",
                ),
                warning(
                    CODE_MULTIPART_PART_UNFRAMED,
                    pointer("unframed", "mixed/itemEncoding"),
                    "multipart part streamed by itemSchema declares the multipart media type 'multipart/related' but no nested encoding, prefixEncoding or itemEncoding, which oasts needs to frame its parts, so under that media type the part is sent and decoded as bytes",
                ),
            ]
        );
    }

    /// A streamed multipart response plan as its outline, its part body limit and whether each part is checked, or `None` for any other plan.
    fn stream_plan_summary(plan: &ResponseMediaPlan) -> Option<(String, u64, bool)> {
        let multipart = plan.multipart.as_ref()?;
        match multipart {
            MultipartResponsePlan::Stream { limit, checked, .. } => {
                Some((response_plan_outline(multipart), *limit, *checked))
            }
            MultipartResponsePlan::Named(_) | MultipartResponsePlan::Positional(_) => None,
        }
    }

    #[test]
    fn a_streamed_multipart_response_plans_one_slot_and_is_diagnosed_through_it() {
        let string = || json!({ "type": "string" });
        let document = response_document(
            "3.2.0",
            &[
                (
                    "images",
                    json!({ "multipart/mixed": {
                        "itemSchema": { "$comment": "A single data image from the device" },
                        "itemEncoding": { "contentType": "image/jpg" }
                    } }),
                ),
                (
                    "objects",
                    json!({ "multipart/mixed": {
                        "itemSchema": { "type": "object" },
                        "itemEncoding": { "contentType": "text/plain" }
                    } }),
                ),
                (
                    "text",
                    json!({ "multipart/form-data": { "itemSchema": one_property("note", string()) } }),
                ),
                (
                    "formByName",
                    json!({ "multipart/form-data": {
                        "itemSchema": one_property("note", string()),
                        "encoding": { "note": { "contentType": "text/plain" } }
                    } }),
                ),
                // An item that names no part is refused, and by-name `encoding` beside it is not reported on top.
                (
                    "formUnnamed",
                    json!({ "multipart/form-data": {
                        "itemSchema": string(),
                        "encoding": { "note": {} }
                    } }),
                ),
                // A schema admitting no item fails the first part under response validation, as a JSON sequence's does.
                (
                    "never",
                    json!({ "multipart/mixed": { "itemSchema": false } }),
                ),
                (
                    "buffered",
                    json!({ "multipart/mixed": { "schema": { "type": "array" } } }),
                ),
            ],
        );
        let (plans, mut diagnostics) = response_plans(&document);
        diagnostics.sort_by(|left, right| left.2.cmp(&right.2));
        let summaries = plans
            .iter()
            .map(|(id, plan)| (id.as_str(), stream_plan_summary(plan)))
            .collect::<Vec<_>>();
        let stream = |outline: &str, checked: bool| Some((outline.to_owned(), 67_108_864, checked));
        assert_eq!(
            summaries,
            vec![
                ("buffered", None),
                ("formByName", stream("stream<text>", true)),
                ("formUnnamed", None),
                ("images", stream("stream<binary>", false)),
                ("never", stream("stream<text>", true)),
                ("objects", stream("stream<json>", true)),
                ("text", stream("stream<text>", true)),
            ]
        );
        let pointer = |id: &str, rest: &str| {
            format!("/paths/~1{id}/get/responses/200/content/multipart~1{rest}")
        };
        assert_eq!(
            diagnostics,
            vec![
                (
                    CODE_ARRAY_FORM_DATA_ENCODING_IGNORED.to_owned(),
                    Severity::Warning,
                    pointer("formByName", "form-data/encoding/note"),
                    "encoding 'note' on response media 'multipart/form-data' is ignored: multipart/form-data streamed by itemSchema is decoded part by part, so only itemEncoding applies".to_owned(),
                ),
                (
                    "OASTS5202".to_owned(),
                    Severity::Error,
                    pointer("formUnnamed", "form-data"),
                    "OpenAPI 3.2 multipart/form-data streamed by itemSchema needs its item schema to name each part: an object with exactly one property names it, since the property name of each item populates its part's Content-Disposition name (OpenAPI 3.2 §4.14.5.3), and an item schema that constrains nothing ({}) or an object with no properties, an additionalProperties schema (not true) and maxProperties: 1 lets the server name it; the itemSchema of response media 'multipart/form-data' is none of these, so no part of the stream can be decoded".to_owned(),
                ),
                // An item admitting no value converts no text, so every part fails.
                (
                    CODE_RESPONSE_BODY_UNSATISFIABLE.to_owned(),
                    Severity::Warning,
                    pointer("never", "mixed"),
                    "response '200' media 'multipart/mixed' streams its parts by itemSchema but its item schema admits no value, so every part a response streams under this media fails decoding and ends the iteration with a SequenceStreamFailure".to_owned(),
                ),
                (
                    CODE_RESPONSE_PART_CONTENT_TYPE_IGNORED.to_owned(),
                    Severity::Warning,
                    pointer("objects", "mixed/itemEncoding"),
                    "multipart response part streamed by itemSchema declares contentType \"text/plain\", but its schema admits no string, so the part decodes as json instead".to_owned(),
                ),
            ]
        );
    }

    #[test]
    fn a_streamed_byte_part_is_bounded_by_its_max_length_and_any_other_part_by_the_default() {
        // A part that constrains nothing but its length is bytes under a byte-only contentType, so its maxLength counts bytes.
        let bounded = |max_length: u64| json!({ "maxLength": max_length });
        let mut document = response_document(
            "3.2.0",
            &[
                (
                    "above",
                    json!({ "multipart/mixed": {
                        "itemSchema": bounded(100_000_000),
                        "itemEncoding": { "contentType": "video/mp4" }
                    } }),
                ),
                (
                    "below",
                    json!({ "multipart/mixed": {
                        "itemSchema": { "$ref": "#/components/schemas/Clip" },
                        "itemEncoding": { "contentType": "video/mp4" }
                    } }),
                ),
                (
                    "form",
                    json!({ "multipart/form-data": {
                        "itemSchema": one_property("file", bounded(2048)),
                        "itemEncoding": { "contentType": "image/png" }
                    } }),
                ),
                // A text maxLength counts characters, not bytes, so it does not bound the part body.
                (
                    "text",
                    json!({ "multipart/mixed": { "itemSchema": { "type": "string", "maxLength": 10 } } }),
                ),
                // A nested part is split into parts of its own, so a length on it bounds no part body.
                (
                    "nested",
                    json!({ "multipart/mixed": {
                        "itemSchema": { "type": "array", "prefixItems": [{ "type": "string" }], "maxLength": 10 },
                        "itemEncoding": { "contentType": "multipart/mixed", "prefixEncoding": [{}] }
                    } }),
                ),
            ],
        );
        document["components"]["schemas"]["Clip"] = bounded(1024);
        let (plans, diagnostics) = response_plans(&document);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let summaries = plans
            .iter()
            .map(|(id, plan)| (id.as_str(), stream_plan_summary(plan)))
            .collect::<Vec<_>>();
        assert_eq!(
            summaries,
            vec![
                (
                    "above",
                    Some(("stream<binary>".to_owned(), 100_000_000, false))
                ),
                ("below", Some(("stream<binary>".to_owned(), 1024, false))),
                ("form", Some(("stream<binary>".to_owned(), 2048, false))),
                (
                    "nested",
                    Some(("stream<[text, ...wire]>".to_owned(), 67_108_864, false))
                ),
                ("text", Some(("stream<text>".to_owned(), 67_108_864, true))),
            ]
        );
    }

    #[test]
    fn image_and_video_part_media_are_byte_only() {
        // OAS 3.2 §4.15.4.8 and §4.15.4.9 declare `image/jpg` and `video/mp4` parts.
        assert!(binary_only_media(&["image/jpg".to_owned()]));
        assert!(binary_only_media(&["video/mp4".to_owned()]));
        assert!(!binary_only_media(&[
            "video/mp4".to_owned(),
            "text/plain".to_owned()
        ]));
    }

    #[test]
    fn a_multipart_response_before_3_2_is_not_decoded_by_position() {
        let document = response_document(
            "3.1.1",
            &[
                (
                    "array",
                    json!({ "multipart/mixed": { "schema": { "type": "array", "items": { "type": "string" } } } }),
                ),
                ("absent", json!({ "multipart/mixed": {} })),
            ],
        );
        let (plans, diagnostics) = response_plans(&document);
        assert_eq!(plans["array"].decoder, DecoderClass::MultipartUnnamed);
        assert_eq!(plans["absent"].decoder, DecoderClass::MultipartUnnamed);
        let messages = diagnostics
            .iter()
            .filter(|(code, ..)| code == "OASTS5202")
            .map(|(.., message)| message.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            messages,
            ["multipart response media 'multipart/mixed' has no part-to-property mapping; only multipart/form-data names its parts (RFC 7578 section 4.2 Content-Disposition), so nothing decides which declared property a part belongs to";
                2]
        );
    }

    #[test]
    fn an_ordered_unnamed_multipart_response_decodes_each_part_by_its_slot() {
        let document = response_document(
            "3.2.0",
            &[
                // OAS 3.2 §4.15.4.6: a JSON metadata part, then an image part whose empty schema `image/*` makes bytes, then any parts at all.
                (
                    "readDocument",
                    json!({ "multipart/mixed": {
                        "schema": {
                            "type": "array",
                            "prefixItems": [
                                { "type": "object", "properties": { "author": { "type": "string" } } },
                                {}
                            ]
                        },
                        "prefixEncoding": [{}, { "contentType": "image/*" }]
                    } }),
                ),
                // No schema: any parts, the first two described by position.
                (
                    "readPair",
                    json!({ "multipart/mixed": {
                        "prefixEncoding": [{}, { "contentType": "text/plain" }]
                    } }),
                ),
                // `items: false` closes the tuple; an array value is one JSON part.
                (
                    "closedParts",
                    json!({ "multipart/mixed": { "schema": {
                        "type": "array",
                        "prefixItems": [{ "type": "array", "items": { "type": "string" } }, { "type": "string" }],
                        "items": false
                    } } }),
                ),
                // An item schema past the prefix decodes every later part.
                (
                    "readTail",
                    json!({ "multipart/mixed": {
                        "schema": { "type": "array", "prefixItems": [{ "type": "string" }], "items": { "$ref": "#/components/schemas/Meta" } },
                        "itemEncoding": { "contentType": "application/json" }
                    } }),
                ),
            ],
        );
        let (plans, diagnostics) = response_plans(&document);
        assert_eq!(diagnostics, Vec::<ReportedDiagnostic>::new());
        let unnamed = |payload| (PartNaming::Unnamed, payload, Vec::new());
        assert_eq!(
            positional_response_summary(&plans["readDocument"]),
            (
                vec![
                    unnamed(MultipartResponsePayload::Json),
                    unnamed(MultipartResponsePayload::Binary)
                ],
                Some(unnamed(MultipartResponsePayload::Wire)),
                2,
                false
            )
        );
        assert_eq!(
            positional_response_summary(&plans["readPair"]),
            (
                vec![
                    unnamed(MultipartResponsePayload::Wire),
                    unnamed(MultipartResponsePayload::Wire)
                ],
                Some(unnamed(MultipartResponsePayload::Wire)),
                0,
                false
            )
        );
        assert_eq!(
            positional_response_summary(&plans["closedParts"]),
            (
                vec![
                    unnamed(MultipartResponsePayload::Json),
                    unnamed(MultipartResponsePayload::Text)
                ],
                None,
                2,
                true
            )
        );
        // `itemEncoding` describes the prefix slot too, as no `prefixEncoding` entry does (§4.14.5.2).
        assert_eq!(
            positional_response_summary(&plans["readTail"]),
            (
                vec![unnamed(MultipartResponsePayload::Json)],
                Some(unnamed(MultipartResponsePayload::Json)),
                1,
                false
            )
        );
    }

    #[test]
    fn a_multipart_response_part_surfaces_the_headers_its_encoding_declares() {
        // OAS 3.2 §4.15.4.7, as a response: Content-ID is `schema: false` and never present, Content-Location is required.
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "components": { "headers": {
                "NoContentId": { "schema": false },
                "ContentLocation": { "required": true, "schema": { "type": "string", "format": "uri" } }
            } },
            "paths": { "/page": { "get": {
                "operationId": "readPage",
                "responses": { "200": { "description": "ok", "content": {
                    "multipart/related; type=\"text/html\"": {
                        "schema": {
                            "prefixItems": [{ "type": "string" }],
                            "items": { "anyOf": [{ "type": "string" }, { "$comment": "binary" }] }
                        },
                        "prefixEncoding": [{
                            "contentType": "text/html",
                            "headers": {
                                "Content-ID": { "$ref": "#/components/headers/NoContentId" },
                                "Content-Location": { "$ref": "#/components/headers/ContentLocation" },
                                "Content-Type": { "schema": { "type": "string" } },
                                "X-Revision": { "schema": { "type": "integer" } },
                                "X-Tags": { "schema": { "type": "array", "items": { "type": "string" } } }
                            }
                        }],
                        "itemEncoding": {
                            "contentType": "text/css,text/javascript,image/*",
                            "headers": {
                                "Content-Location": { "$ref": "#/components/headers/ContentLocation" }
                            }
                        }
                    }
                } } }
            } } }
        });
        let (plans, diagnostics) = response_plans(&document);
        assert_eq!(diagnostics, Vec::<ReportedDiagnostic>::new());
        let location = ("Content-Location".to_owned(), true);
        assert_eq!(
            positional_response_summary(&plans["readPage"]),
            (
                vec![(
                    PartNaming::Unnamed,
                    MultipartResponsePayload::Text,
                    vec![location.clone(), ("X-Revision".to_owned(), false)]
                )],
                // The rest constrains nothing and its media mix text with images, so each part decodes under the media it arrives under.
                Some((
                    PartNaming::Unnamed,
                    MultipartResponsePayload::Selected,
                    vec![location]
                )),
                1,
                false
            )
        );
        let rest = plans["readPage"]
            .multipart
            .as_ref()
            .and_then(MultipartResponsePlan::as_positional)
            .and_then(|plan| plan.rest.as_ref())
            .expect("an open rest");
        assert_eq!(
            rest.shape.selected,
            vec![
                ("text/css".to_owned(), PayloadKind::Text),
                ("text/javascript".to_owned(), PayloadKind::Text),
                ("image/*".to_owned(), PayloadKind::Binary),
            ]
        );
    }

    #[test]
    fn a_response_part_mixing_text_and_byte_media_decodes_by_its_media_where_it_is_ordered_by_position()
     {
        let mixed = || json!({ "contentType": "text/plain, image/png, application/json" });
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "paths": { "/r": { "get": {
                "operationId": "readMixed",
                "responses": { "200": { "description": "ok", "content": { "multipart/mixed": {
                    "schema": { "type": "array", "prefixItems": [
                        {},
                        { "type": "string" },
                        {},
                        {},
                        { "type": "object", "properties": { "inner": {} } }
                    ] },
                    "prefixEncoding": [
                        mixed(),
                        mixed(),
                        { "contentType": "image/png, image/*" },
                        { "contentType": "text/plain, application/xml" },
                        { "contentType": "multipart/form-data", "encoding": { "inner": mixed() } }
                    ]
                } } } }
            } } }
        });
        let (plans, diagnostics) = response_plans(&document);
        assert_eq!(diagnostics, Vec::<ReportedDiagnostic>::new());
        let positional = plans["readMixed"]
            .multipart
            .as_ref()
            .and_then(MultipartResponsePlan::as_positional)
            .expect("a response decoded by position");
        let mixed_arms = vec![
            ("text/plain".to_owned(), PayloadKind::Text),
            ("image/png".to_owned(), PayloadKind::Binary),
            ("application/json".to_owned(), PayloadKind::Json),
        ];
        let shapes = positional
            .prefix
            .iter()
            .map(|part| (part.shape.payload, part.shape.selected.clone()))
            .collect::<Vec<_>>();
        assert_eq!(
            shapes[..4],
            [
                (MultipartResponsePayload::Selected, mixed_arms.clone()),
                // A string schema listing JSON decodes by its media too, each arm taking the payload the request side sends a string under, so its byte media is text; a list of byte media alone and a list of text media alone each keep one decoding.
                (
                    MultipartResponsePayload::Selected,
                    vec![
                        ("text/plain".to_owned(), PayloadKind::Text),
                        ("image/png".to_owned(), PayloadKind::Text),
                        ("application/json".to_owned(), PayloadKind::Json),
                    ]
                ),
                (MultipartResponsePayload::Binary, vec![]),
                (MultipartResponsePayload::Wire, vec![]),
            ]
        );
        // A nested form-data part decodes its parts the same way.
        assert!(
            matches!(
                &positional.prefix[4].shape.nested,
                Some(MultipartResponsePlan::Named(nested))
                    if nested.parts[0].shape.payload == MultipartResponsePayload::Selected
                        && nested.parts[0].shape.selected == mixed_arms
            ),
            "{positional:#?}"
        );
    }

    #[test]
    fn a_response_part_beside_a_media_that_can_be_text_or_bytes_decodes_by_its_own_content_type() {
        // `*/*`, `application/*` and `message/*` match text and byte media alike, and a string would corrupt a multipart body a `multipart/*` range admits, so these parts keep decoding by the Content-Type they arrive under.
        let ranges = ["*/*", "application/*", "message/*", "multipart/*"];
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "paths": { "/r": { "get": {
                "operationId": "readRanges",
                "responses": { "200": { "description": "ok", "content": { "multipart/mixed": {
                    "schema": { "type": "array", "prefixItems": [{}, {}, {}, {}] },
                    "prefixEncoding": ranges
                        .iter()
                        .map(|range| json!({ "contentType": format!("image/png, {range}") }))
                        .collect::<Vec<_>>()
                } } } }
            } } }
        });
        let (plans, _) = response_plans(&document);
        let positional = plans["readRanges"]
            .multipart
            .as_ref()
            .and_then(MultipartResponsePlan::as_positional)
            .expect("a response decoded by position");
        let shapes = positional
            .prefix
            .iter()
            .map(|part| (part.shape.payload, part.shape.selected.clone()))
            .collect::<Vec<_>>();
        assert_eq!(shapes, vec![(MultipartResponsePayload::Wire, vec![]); 4]);
    }

    #[test]
    fn a_response_part_mixing_a_byte_media_with_a_malformed_one_keeps_the_value_as_declared() {
        // A value that is no media type says nothing certain about bytes, so it is a text arm that no received Content-Type matches, kept as written.
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "paths": { "/r": { "get": {
                "operationId": "readOdd",
                "responses": { "200": { "description": "ok", "content": { "multipart/mixed": {
                    "schema": { "type": "array", "prefixItems": [{}] },
                    "prefixEncoding": [{ "contentType": "image/png, not-a-media" }]
                } } } }
            } } }
        });
        let (plans, _) = response_plans(&document);
        let positional = plans["readOdd"]
            .multipart
            .as_ref()
            .and_then(MultipartResponsePlan::as_positional)
            .expect("a response decoded by position");
        assert_eq!(
            (
                positional.prefix[0].shape.payload,
                positional.prefix[0].shape.selected.clone()
            ),
            (
                MultipartResponsePayload::Selected,
                vec![
                    ("image/png".to_owned(), PayloadKind::Binary),
                    ("not-a-media".to_owned(), PayloadKind::Text),
                ]
            )
        );
    }

    #[test]
    fn a_response_part_mixing_text_and_byte_media_decodes_by_its_own_content_type_by_name() {
        // A by-name `multipart/form-data` response keeps the decoding it had before, in every version that parses response encodings.
        for version in ["3.1.1", "3.2.0"] {
            let document = json!({
                "openapi": version,
                "info": { "title": "t", "version": "1" },
                "paths": { "/r": { "get": {
                    "operationId": "readForm",
                    "responses": { "200": { "description": "ok", "content": { "multipart/form-data": {
                        "schema": { "type": "object", "properties": { "p": {} } },
                        "encoding": { "p": { "contentType": "text/plain, image/png" } }
                    } } } }
                } } }
            });
            let (plans, _) = response_plans(&document);
            let multipart = &plans["readForm"].multipart;
            assert!(
                matches!(
                    multipart,
                    Some(MultipartResponsePlan::Named(plan))
                        if plan.parts[0].shape.payload == MultipartResponsePayload::Wire
                            && plan.parts[0].shape.selected.is_empty()
                ),
                "{version}: {multipart:#?}"
            );
        }
    }

    #[test]
    fn a_refused_text_content_type_on_a_positional_response_part_is_reported_once() {
        let document = response_document(
            "3.2.0",
            &[
                (
                    "readObjects",
                    json!({ "multipart/mixed": {
                        "schema": { "type": "array", "items": { "type": "object" } },
                        "prefixEncoding": [{ "contentType": "text/plain" }],
                        "itemEncoding": { "contentType": "text/plain" }
                    } }),
                ),
                // One `itemEncoding` describes both prefix slots and the rest, and is reported once.
                (
                    "readShared",
                    json!({ "multipart/mixed": {
                        "schema": { "type": "array", "prefixItems": [{ "type": "object" }, { "type": "object" }], "items": { "type": "object" } },
                        "itemEncoding": { "contentType": "text/plain" }
                    } }),
                ),
            ],
        );
        let (plans, diagnostics) = response_plans(&document);
        assert_eq!(
            diagnostics,
            vec![
                (
                    CODE_RESPONSE_PART_CONTENT_TYPE_IGNORED.to_owned(),
                    Severity::Warning,
                    "/paths/~1readObjects/get/responses/200/content/multipart~1mixed/prefixEncoding/0".to_owned(),
                    "multipart response part 0 declares contentType \"text/plain\", but its schema admits no string, so the part decodes as json instead".to_owned(),
                ),
                (
                    CODE_RESPONSE_PART_CONTENT_TYPE_IGNORED.to_owned(),
                    Severity::Warning,
                    "/paths/~1readObjects/get/responses/200/content/multipart~1mixed/itemEncoding".to_owned(),
                    "multipart response part 1 declares contentType \"text/plain\", but its schema admits no string, so the part decodes as json instead".to_owned(),
                ),
                (
                    CODE_RESPONSE_PART_CONTENT_TYPE_IGNORED.to_owned(),
                    Severity::Warning,
                    "/paths/~1readShared/get/responses/200/content/multipart~1mixed/itemEncoding".to_owned(),
                    "multipart response part 0 declares contentType \"text/plain\", but its schema admits no string, so the part decodes as json instead".to_owned(),
                ),
            ]
        );
        assert_eq!(
            positional_response_summary(&plans["readObjects"]),
            (
                vec![(
                    PartNaming::Unnamed,
                    MultipartResponsePayload::Json,
                    Vec::new()
                )],
                Some((
                    PartNaming::Unnamed,
                    MultipartResponsePayload::Json,
                    Vec::new()
                )),
                0,
                false
            )
        );
    }

    #[test]
    fn positional_encodings_on_a_response_not_decoded_by_position_are_reported_as_ignored() {
        let array = || json!({ "type": "array", "items": { "type": "string" } });
        let object = || json!({ "type": "object", "properties": { "note": { "type": "string" } } });
        let document = response_document(
            "3.2.0",
            &[
                (
                    "object",
                    json!({ "multipart/mixed": { "schema": object(), "itemEncoding": {} } }),
                ),
                (
                    "composed",
                    json!({ "multipart/mixed": {
                        "schema": { "$ref": "#/components/schemas/List", "prefixItems": [{ "type": "string" }] },
                        "prefixEncoding": [{}]
                    } }),
                ),
                (
                    "formObject",
                    json!({ "multipart/form-data": { "schema": object(), "prefixEncoding": [{}], "itemEncoding": {} } }),
                ),
                (
                    "formAbsent",
                    json!({ "multipart/form-data": { "prefixEncoding": [{}] } }),
                ),
                (
                    "range",
                    json!({ "multipart/*": { "schema": array(), "x-oasts-streaming": true, "prefixEncoding": [{}] } }),
                ),
                (
                    "streamed",
                    json!({ "multipart/mixed": { "x-oasts-streaming": true, "itemEncoding": {} } }),
                ),
                // Decoded by position, so they describe its parts.
                (
                    "positional",
                    json!({ "multipart/mixed": { "schema": array(), "prefixEncoding": [{}], "itemEncoding": {} } }),
                ),
                (
                    "schemaless",
                    json!({ "multipart/mixed": { "prefixEncoding": [{}] } }),
                ),
            ],
        );
        let (_, diagnostics) = response_plans(&document);
        let ignored = diagnostics
            .iter()
            .filter(|(code, ..)| code == CODE_POSITIONAL_ENCODING_IGNORED)
            .map(|(_, severity, pointer, message)| (*severity, pointer.as_str(), message.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(
            ignored,
            vec![
                (
                    Severity::Warning,
                    "/paths/~1object/get/responses/200/content/multipart~1mixed",
                    "itemEncoding on response media 'multipart/mixed' is ignored: the response schema is not an array schema, so the response is not decoded by position",
                ),
                (
                    Severity::Warning,
                    "/paths/~1composed/get/responses/200/content/multipart~1mixed",
                    "prefixEncoding on response media 'multipart/mixed' is ignored: the response schema is an array only through allOf, oneOf or anyOf, which decoding by position does not resolve",
                ),
                (
                    Severity::Warning,
                    "/paths/~1formObject/get/responses/200/content/multipart~1form-data",
                    "prefixEncoding and itemEncoding on response media 'multipart/form-data' are ignored: the response schema is not an array schema, so the response is not decoded by position",
                ),
                (
                    Severity::Warning,
                    "/paths/~1formAbsent/get/responses/200/content/multipart~1form-data",
                    "prefixEncoding on response media 'multipart/form-data' is ignored: the response has no array schema, so it is decoded by name, not by position",
                ),
                (
                    Severity::Warning,
                    "/paths/~1range/get/responses/200/content/multipart~1*",
                    "prefixEncoding on response media 'multipart/*' is ignored: the media type is a range, so the response is not decoded by position",
                ),
                (
                    Severity::Warning,
                    "/paths/~1streamed/get/responses/200/content/multipart~1mixed",
                    "itemEncoding on response media 'multipart/mixed' is ignored: the response is marked x-oasts-streaming, so it is read as a byte stream, not decoded by position",
                ),
            ]
        );
    }

    #[test]
    fn array_modelled_form_data_response_names_each_part_after_its_item_property() {
        let one =
            |name: &str, schema: Value| json!({ "type": "object", "properties": { name: schema } });
        let document = response_document(
            "3.2.0",
            &[
                (
                    "readForm",
                    json!({ "multipart/form-data": {
                        "schema": {
                            "type": "array",
                            "prefixItems": [one("meta", json!({ "$ref": "#/components/schemas/Meta" })), one("file", json!({}))],
                            "items": one("note", json!({ "type": "string" }))
                        },
                        // `style` makes the note's contentType ignored, so it keeps the text its schema implies; a form-data part surfaces no header.
                        "prefixEncoding": [{ "headers": { "X-Trace": { "schema": { "type": "string" } } } }, { "contentType": "image/png" }],
                        "itemEncoding": { "contentType": "application/json", "style": "form" }
                    } }),
                ),
                // `items: {}`, the generic name/value pair, and the rest `prefixItems` alone leaves open are caller-named.
                (
                    "readCaller",
                    json!({ "multipart/form-data": { "schema": {
                        "type": "array",
                        "prefixItems": [{ "type": "object", "additionalProperties": { "type": "object" }, "maxProperties": 1 }],
                        "items": {}
                    } } }),
                ),
                (
                    "readOpen",
                    json!({ "multipart/form-data": { "schema": {
                        "type": "array",
                        "prefixItems": [one("a", json!({ "type": "string" }))]
                    } } }),
                ),
                (
                    "readClosed",
                    json!({ "multipart/form-data": { "schema": {
                        "type": "array",
                        "prefixItems": [one("a", json!({ "type": "string" }))],
                        "items": false
                    } } }),
                ),
            ],
        );
        let (plans, diagnostics) = response_plans(&document);
        assert_eq!(diagnostics, Vec::<ReportedDiagnostic>::new());
        let named = |name: &str, payload| (PartNaming::Named(name.to_owned()), payload, Vec::new());
        let caller = |payload| (PartNaming::Caller, payload, Vec::new());
        assert_eq!(
            positional_response_summary(&plans["readForm"]),
            (
                vec![
                    named("meta", MultipartResponsePayload::Json),
                    named("file", MultipartResponsePayload::Binary)
                ],
                Some(named("note", MultipartResponsePayload::Text)),
                2,
                false
            )
        );
        assert_eq!(
            positional_response_summary(&plans["readCaller"]),
            (
                vec![caller(MultipartResponsePayload::Json)],
                Some(caller(MultipartResponsePayload::Wire)),
                1,
                false
            )
        );
        assert_eq!(
            positional_response_summary(&plans["readOpen"]),
            (
                vec![named("a", MultipartResponsePayload::Text)],
                Some(caller(MultipartResponsePayload::Wire)),
                1,
                false
            )
        );
        assert_eq!(
            positional_response_summary(&plans["readClosed"]),
            (
                vec![named("a", MultipartResponsePayload::Text)],
                None,
                1,
                true
            )
        );
        // Decoded by position, it has no by-name plan.
        assert_eq!(
            plans["readForm"]
                .multipart
                .as_ref()
                .and_then(MultipartResponsePlan::as_named),
            None
        );
        assert_eq!(
            plans["readForm"]
                .multipart
                .clone()
                .and_then(MultipartResponsePlan::into_named),
            None
        );
    }

    #[test]
    fn by_name_encoding_on_an_array_modelled_form_data_response_is_reported_as_ignored() {
        let one =
            |name: &str| json!({ "type": "object", "properties": { name: { "type": "string" } } });
        let encoding = || json!({ "a": { "contentType": "text/plain" }, "b": {} });
        let document = response_document(
            "3.2.0",
            &[
                (
                    "positional",
                    json!({ "multipart/form-data": {
                        "schema": { "type": "array", "prefixItems": [one("a"), one("b")] },
                        "encoding": encoding()
                    } }),
                ),
                // Decoded by name, the entries describe its parts.
                (
                    "object",
                    json!({ "multipart/form-data": {
                        "schema": { "type": "object", "properties": { "a": { "type": "string" } } },
                        "encoding": encoding()
                    } }),
                ),
                (
                    "unnamedItem",
                    json!({ "multipart/form-data": {
                        "schema": { "type": "array", "prefixItems": [{ "type": "object", "properties": { "a": {}, "b": {} } }] },
                        "encoding": encoding()
                    } }),
                ),
                // A byte stream decodes no part at all.
                (
                    "streamed",
                    json!({ "multipart/form-data": {
                        "schema": { "type": "array", "prefixItems": [one("a")] },
                        "x-oasts-streaming": true,
                        "encoding": encoding()
                    } }),
                ),
            ],
        );
        let (_, diagnostics) = response_plans(&document);
        let ignored = diagnostics
            .iter()
            .filter(|(code, ..)| code == CODE_ARRAY_FORM_DATA_ENCODING_IGNORED)
            .map(|(_, severity, pointer, message)| (*severity, pointer.as_str(), message.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(
            ignored,
            vec![
                (
                    Severity::Warning,
                    "/paths/~1positional/get/responses/200/content/multipart~1form-data/encoding/a",
                    "encoding 'a' on response media 'multipart/form-data' is ignored: array-modelled multipart/form-data is decoded by position, so only prefixEncoding and itemEncoding apply",
                ),
                (
                    Severity::Warning,
                    "/paths/~1positional/get/responses/200/content/multipart~1form-data/encoding/b",
                    "encoding 'b' on response media 'multipart/form-data' is ignored: array-modelled multipart/form-data is decoded by position, so only prefixEncoding and itemEncoding apply",
                ),
            ]
        );
    }

    #[test]
    fn array_modelled_form_data_response_whose_item_names_no_part_is_decoded_by_name() {
        let one =
            |name: &str| json!({ "type": "object", "properties": { name: { "type": "string" } } });
        let document = response_document(
            "3.2.0",
            &[
                (
                    "twoProperties",
                    json!({ "multipart/form-data": {
                        "schema": {
                            "type": "array",
                            "prefixItems": [one("a"), { "type": "object", "properties": { "b": {}, "c": {} } }]
                        },
                        "prefixEncoding": [{}, {}]
                    } }),
                ),
                // Only the rest can be an unconstrained caller-named slot.
                (
                    "emptyPrefix",
                    json!({ "multipart/form-data": { "schema": { "type": "array", "prefixItems": [{}] } } }),
                ),
                // A union of single-property objects is not one.
                (
                    "unionRest",
                    json!({ "multipart/form-data": { "schema": {
                        "type": "array",
                        "prefixItems": [one("a")],
                        "items": { "oneOf": [one("b"), one("c")] }
                    } } }),
                ),
                (
                    "pairOfTwo",
                    json!({ "multipart/form-data": { "schema": {
                        "type": "array",
                        "items": { "type": "object", "additionalProperties": { "type": "string" }, "maxProperties": 2 }
                    } } }),
                ),
            ],
        );
        let (plans, diagnostics) = response_plans(&document);
        for plan in plans.values() {
            assert_eq!(plan.decoder, DecoderClass::Multipart);
            assert!(
                plan.multipart
                    .as_ref()
                    .and_then(MultipartResponsePlan::as_positional)
                    .is_none()
            );
        }
        let rule = "OpenAPI 3.2 array-modelled multipart/form-data needs each item schema to name its part, as an object with exactly one property, which names the part, or as an object with no properties, an additionalProperties schema (not true) and maxProperties: 1, which lets the server name it";
        let prefix_message = |index: usize| {
            format!(
                "{rule}; item {index} of response media 'multipart/form-data' is neither, so the response is decoded by part name into an object instead"
            )
        };
        let rest_message = |index: usize| {
            format!(
                "{rule}, and the items past prefixItems may instead constrain nothing (items: {{}}); the item schema of the items from item {index} on of response media 'multipart/form-data' is none of these, so the response is decoded by part name into an object instead"
            )
        };
        let pointer =
            |id: &str| format!("/paths/~1{id}/get/responses/200/content/multipart~1form-data");
        // Its positional Encoding Objects get no OASTS5116 beside it.
        assert_eq!(
            diagnostics,
            vec![
                (
                    "OASTS5207".to_owned(),
                    Severity::Warning,
                    pointer("twoProperties"),
                    prefix_message(1)
                ),
                (
                    "OASTS5207".to_owned(),
                    Severity::Warning,
                    pointer("emptyPrefix"),
                    prefix_message(0)
                ),
                (
                    "OASTS5207".to_owned(),
                    Severity::Warning,
                    pointer("unionRest"),
                    rest_message(1)
                ),
                (
                    "OASTS5207".to_owned(),
                    Severity::Warning,
                    pointer("pairOfTwo"),
                    rest_message(0)
                ),
            ]
        );
    }

    /// A request part as its payload kinds, or, for a nested part, its media type and an outline of its own parts.
    fn field_outline(field: &FormFieldPlan) -> String {
        let media = field.serialization.content_media();
        match &field.nested {
            Some(NestedPartsPlan::Positional(parts)) => format!(
                "{}{}",
                media.map_or("", |media| media.values[0].as_str()),
                parts_outline(parts)
            ),
            Some(NestedPartsPlan::Named(fields)) => format!(
                "{}{{{}}}",
                media.map_or("", |media| media.values[0].as_str()),
                fields
                    .iter()
                    .map(|field| format!(
                        "{}{}: {}",
                        field.name,
                        if field.required { "" } else { "?" },
                        field_outline(field)
                    ))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            None => media
                .expect("a multipart part in these tests is content-serialized")
                .payloads
                .iter()
                .map(|payload| payload.as_str())
                .collect::<Vec<_>>()
                .join("|"),
        }
    }

    /// The slots of a body or nested part encoded by position: `name=` for a named slot, `?` past the required count, `...` for the rest.
    fn parts_outline(parts: &PositionalPartsPlan) -> String {
        let part = |part: &PositionalPartPlan| {
            let naming = match &part.naming {
                PartNaming::Unnamed => String::new(),
                PartNaming::Named(name) => format!("{name}="),
                PartNaming::Caller => "*=".to_owned(),
            };
            format!("{naming}{}", field_outline(&part.value))
        };
        let mut slots = parts
            .prefix
            .iter()
            .map(|slot| {
                if slot.value.required {
                    part(slot)
                } else {
                    format!("{}?", part(slot))
                }
            })
            .collect::<Vec<_>>();
        slots.extend(parts.rest.iter().map(|rest| format!("...{}", part(rest))));
        format!("[{}]", slots.join(", "))
    }

    fn body_outline(plan: Option<&BodyPlan>) -> String {
        match plan {
            Some(BodyPlan::Multipart { fields, .. }) => format!(
                "{{{}}}",
                fields
                    .iter()
                    .map(|field| format!("{}: {}", field.name, field_outline(field)))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            plan => parts_outline(
                plan.and_then(BodyPlan::positional_parts)
                    .expect("a multipart body")
                    .1,
            ),
        }
    }

    #[test]
    fn a_nested_multipart_request_part_is_encoded_by_its_own_parts() {
        let nested = |schema: Value, encoding: Value| {
            json!({ "multipart/mixed": {
                "schema": { "type": "array", "prefixItems": [schema] },
                "prefixEncoding": [encoding]
            } })
        };
        let document = operation_document(&[
            // OAS 3.2 §4.15.4.10, with its XML part's schema a string.
            (
                "sendBundle",
                json!({ "multipart/mixed": {
                    "schema": {
                        "type": "array",
                        "prefixItems": [
                            { "type": "array" },
                            { "type": "array", "prefixItems": [{ "type": "string" }, { "type": "string" }, {}] }
                        ]
                    },
                    "prefixEncoding": [
                        {},
                        { "contentType": "multipart/mixed", "prefixEncoding": [
                            { "contentType": "application/xml" }, {}, { "contentType": "image/png" }
                        ] }
                    ]
                } }),
            ),
            // Two nested levels.
            (
                "twoLevels",
                nested(
                    json!({ "type": "array", "prefixItems": [
                        { "type": "object" },
                        { "type": "array", "prefixItems": [{ "type": "string" }, {}] }
                    ] }),
                    json!({ "contentType": "multipart/mixed", "prefixEncoding": [
                        {},
                        { "contentType": "multipart/mixed", "prefixEncoding": [{}, { "contentType": "image/png" }] }
                    ] }),
                ),
            ),
            // An object value under a nested multipart/form-data is encoded by name, an array value by position.
            (
                "nestedForm",
                nested(
                    json!({ "type": "object", "required": ["a"], "properties": { "a": { "type": "string" }, "b": { "type": "object" } } }),
                    json!({ "contentType": "multipart/form-data", "encoding": { "a": { "contentType": "text/plain" } } }),
                ),
            ),
            (
                "nestedArrayForm",
                nested(
                    json!({ "type": "array", "prefixItems": [{ "type": "object", "properties": { "a": { "type": "string" } } }], "items": {} }),
                    json!({ "contentType": "multipart/form-data", "prefixEncoding": [{}] }),
                ),
            ),
            // An unconstrained value nests: `prefixEncoding` adds optional slots, and the rest stays closed without `itemEncoding`.
            (
                "unconstrained",
                nested(
                    json!({}),
                    json!({ "contentType": "multipart/mixed", "prefixEncoding": [{}, { "contentType": "text/plain" }] }),
                ),
            ),
            // Without nested fields a multipart contentType is carried as bytes, while a list keeps the value's own payload.
            (
                "notNested",
                nested(
                    json!({ "type": "array" }),
                    json!({ "contentType": "multipart/mixed" }),
                ),
            ),
            (
                "list",
                nested(
                    json!({ "type": "array" }),
                    json!({ "contentType": "multipart/mixed, application/json", "prefixEncoding": [{}] }),
                ),
            ),
            // Under a by-name outer: an array property nests each item, a tuple is one nested part, and a binary upload stays the caller's bytes, `allOf` with an object included.
            (
                "sendForm",
                json!({ "multipart/form-data": {
                    "schema": { "type": "object", "properties": {
                        "bundles": { "type": "array", "items": { "type": "array", "prefixItems": [{ "type": "object" }, { "type": "string" }] } },
                        "tuple": { "type": "array", "prefixItems": [{ "type": "string" }] },
                        "upload": { "type": "string", "format": "binary" },
                        "both": { "allOf": [
                            { "type": "string", "format": "binary" },
                            { "type": "object", "properties": { "a": { "type": "string" } } }
                        ] }
                    } },
                    "encoding": {
                        "bundles": { "contentType": "multipart/mixed", "prefixEncoding": [{}, { "contentType": "text/plain" }] },
                        "tuple": { "contentType": "multipart/mixed", "prefixEncoding": [{}] },
                        "upload": { "contentType": "multipart/mixed", "prefixEncoding": [{}] },
                        "both": { "contentType": "multipart/form-data", "encoding": { "a": {} } }
                    }
                } }),
            ),
        ]);
        let (bodies, _) = positional_bodies(&document);
        let outline = |id: &str| body_outline(bodies[id].as_ref());
        assert_eq!(
            outline("sendBundle"),
            "[json, multipart/mixed[text, text, binary]]"
        );
        assert_eq!(
            outline("twoLevels"),
            "[multipart/mixed[json, multipart/mixed[text, binary]]]"
        );
        assert_eq!(
            outline("nestedForm"),
            "[multipart/form-data{a: text, b?: json}]"
        );
        assert_eq!(
            outline("nestedArrayForm"),
            "[multipart/form-data[a=text, ...*=binary]]"
        );
        assert_eq!(
            outline("unconstrained"),
            "[multipart/mixed[binary?, text?]]"
        );
        assert_eq!(outline("notNested"), "[binary]");
        assert_eq!(outline("list"), "[json|json]");
        assert_eq!(
            outline("sendForm"),
            "{bundles: multipart/mixed[json, text], tuple: multipart/mixed[text], upload: binary, both: binary}"
        );
    }

    #[test]
    fn a_positional_body_admitting_no_part_warns_that_every_call_fails() {
        let operations = [
            // No `prefixItems` and a closed rest: `items: false`, or no `items` and no `itemEncoding` to describe later parts; a `prefixEncoding` entry adds no slot past a closed rest.
            (
                "closed",
                json!({ "multipart/mixed": { "schema": { "type": "array", "prefixItems": [], "items": false } } }),
            ),
            (
                "undescribed",
                json!({ "multipart/related": { "schema": { "type": "array", "prefixItems": [] } } }),
            ),
            (
                "formData",
                json!({ "multipart/form-data": {
                    "schema": { "type": "array", "prefixItems": [], "items": false },
                    "prefixEncoding": [{ "contentType": "text/plain" }]
                } }),
            ),
            // One slot, or an open rest, admits a part.
            (
                "oneSlot",
                json!({ "multipart/mixed": { "schema": { "type": "array", "prefixItems": [{ "type": "string" }], "items": false } } }),
            ),
            (
                "described",
                json!({ "multipart/mixed": {
                    "schema": { "type": "array", "prefixItems": [] },
                    "itemEncoding": { "contentType": "text/plain" }
                } }),
            ),
        ];
        let document = operation_document(&operations);
        let (bodies, diagnostics) = positional_bodies(&document);
        assert_eq!(
            ["closed", "undescribed", "formData", "oneSlot", "described"]
                .map(|id| body_outline(bodies[id].as_ref())),
            ["[]", "[]", "[]", "[text]", "[...text]"]
        );
        let warned = diagnostics
            .iter()
            .filter(|(code, ..)| code == CODE_MULTIPART_BODY_UNSENDABLE)
            .map(|(_, severity, pointer, message)| (*severity, pointer.clone(), message.clone()))
            .collect::<Vec<_>>();
        assert_eq!(
            warned,
            [
                ("closed", "multipart~1mixed", "multipart/mixed"),
                ("undescribed", "multipart~1related", "multipart/related"),
                ("formData", "multipart~1form-data", "multipart/form-data"),
            ]
            .map(|(id, key, media)| (
                Severity::Warning,
                format!("/paths/~1{id}/post/requestBody/content/{key}"),
                format!(
                    "request body media '{media}' is encoded by position but its schema admits no part, and a multipart body carries at least one part (RFC 2046 §5.1.1), so every call with this body fails with outcome \"request-encode\""
                )
            ))
        );

        // Before OpenAPI 3.2 such a body is not encoded by position, so it is not reported.
        let mut earlier = operation_document(&operations[..1]);
        earlier["openapi"] = json!("3.1.0");
        let (_, diagnostics) = positional_bodies(&earlier);
        assert!(
            diagnostics
                .iter()
                .all(|(code, ..)| code != CODE_MULTIPART_BODY_UNSENDABLE),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn a_part_under_one_multipart_media_without_nested_fields_is_carried_as_bytes() {
        let slot = |schema: Value, content_type: &str| {
            json!({ "multipart/mixed": {
                "schema": { "type": "array", "prefixItems": [schema] },
                "prefixEncoding": [{ "contentType": content_type }]
            } })
        };
        let by_name = |content_type: &str| {
            json!({ "multipart/form-data": {
                "schema": { "type": "object", "properties": { "bundle": { "type": "array" } } },
                "encoding": { "bundle": { "contentType": content_type } }
            } })
        };
        let operations = [
            // One concrete multipart media type is bytes whatever the schema says.
            (
                "object",
                slot(
                    json!({ "type": "object", "properties": { "a": { "type": "string" } } }),
                    "multipart/related",
                ),
            ),
            ("unconstrained", slot(json!({}), "multipart/mixed")),
            // A part by name of top-level form data, its array property one part per item.
            ("byName", by_name("multipart/mixed")),
            // In a list of a part constraining nothing, the multipart arm is a byte arm, and a list of byte media only is bytes as a whole.
            ("mixedList", slot(json!({}), "text/plain, multipart/mixed")),
            ("byteList", slot(json!({}), "image/png, multipart/mixed")),
            // A range, a list under a schema that constrains the value, and a binary upload are left as they were.
            ("range", slot(json!({}), "multipart/*")),
            ("rangeList", slot(json!({}), "text/plain, multipart/*")),
            (
                "constrainedList",
                slot(
                    json!({ "type": "array" }),
                    "application/json, multipart/mixed",
                ),
            ),
            (
                "upload",
                slot(
                    json!({ "type": "string", "format": "binary" }),
                    "multipart/mixed",
                ),
            ),
        ];
        let document = operation_document(&operations);
        let (bodies, diagnostics) = positional_bodies(&document);
        let outline = |id: &str| body_outline(bodies[id].as_ref());
        assert_eq!(
            [
                "object",
                "unconstrained",
                "byName",
                "mixedList",
                "byteList",
                "range",
                "rangeList",
                "constrainedList",
                "upload"
            ]
            .map(outline),
            [
                "[binary]",
                "[binary]",
                "{bundle: binary}",
                "[text|binary]",
                "[binary|binary]",
                "[text]",
                "[text|text]",
                "[json|json]",
                "[binary]",
            ]
        );
        let message = |label: &str, media: &str| {
            format!(
                "multipart part {label} declares the multipart media type '{media}' but no nested encoding, prefixEncoding or itemEncoding, which oasts needs to frame its parts, so under that media type the part is sent and decoded as bytes"
            )
        };
        let pointer = |id: &str, rest: &str| {
            format!("/paths/~1{id}/post/requestBody/content/multipart~1{rest}")
        };
        let unframed = diagnostics
            .iter()
            .filter(|(code, ..)| code == CODE_MULTIPART_PART_UNFRAMED)
            .map(|(_, severity, pointer, message)| (*severity, pointer.clone(), message.clone()))
            .collect::<Vec<_>>();
        assert_eq!(
            unframed,
            [
                ("object", "mixed/prefixEncoding/0", "0", "multipart/related"),
                (
                    "unconstrained",
                    "mixed/prefixEncoding/0",
                    "0",
                    "multipart/mixed"
                ),
                (
                    "byName",
                    "form-data/encoding/bundle",
                    "'bundle'",
                    "multipart/mixed"
                ),
                (
                    "mixedList",
                    "mixed/prefixEncoding/0",
                    "0",
                    "multipart/mixed"
                ),
                ("byteList", "mixed/prefixEncoding/0", "0", "multipart/mixed"),
            ]
            .map(|(id, rest, label, media)| (
                Severity::Warning,
                pointer(id, rest),
                message(label, media)
            ))
        );

        // Before OpenAPI 3.2 a part has no nesting to declare, so its multipart media type keeps the value's payload.
        let mut earlier = operation_document(&[("byName", by_name("multipart/mixed"))]);
        earlier["openapi"] = json!("3.1.0");
        let (bodies, diagnostics) = positional_bodies(&earlier);
        assert_eq!(body_outline(bodies["byName"].as_ref()), "{bundle: text}");
        assert_eq!(diagnostics, vec![]);

        // A response part is decoded as bytes under such a media type, and so is the multipart arm of a list.
        let response = json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "paths": { "/r": { "get": {
                "operationId": "readBundles",
                "responses": { "200": { "description": "ok", "content": { "multipart/mixed": {
                    "schema": { "type": "array", "prefixItems": [{ "type": "object" }, {}, {}] },
                    "prefixEncoding": [
                        { "contentType": "multipart/mixed" },
                        { "contentType": "text/plain, multipart/mixed" },
                        { "contentType": "multipart/*" }
                    ]
                } } } }
            } } }
        });
        let (plans, diagnostics) = response_plans(&response);
        let positional = plans["readBundles"]
            .multipart
            .as_ref()
            .and_then(MultipartResponsePlan::as_positional)
            .expect("a response decoded by position");
        let shapes = positional
            .prefix
            .iter()
            .map(|part| (part.shape.payload, part.shape.selected.clone()))
            .collect::<Vec<_>>();
        assert_eq!(
            shapes,
            [
                (MultipartResponsePayload::Binary, vec![]),
                (
                    MultipartResponsePayload::Selected,
                    vec![
                        ("text/plain".to_owned(), PayloadKind::Text),
                        ("multipart/mixed".to_owned(), PayloadKind::Binary)
                    ]
                ),
                (MultipartResponsePayload::Wire, vec![]),
            ]
        );
        let unframed = diagnostics
            .iter()
            .filter(|(code, ..)| code == CODE_MULTIPART_PART_UNFRAMED)
            .map(|(_, _, pointer, message)| (pointer.clone(), message.clone()))
            .collect::<Vec<_>>();
        let pointer = |index: usize| {
            format!("/paths/~1r/get/responses/200/content/multipart~1mixed/prefixEncoding/{index}")
        };
        assert_eq!(
            unframed,
            [
                (pointer(0), message("0", "multipart/mixed")),
                (pointer(1), message("1", "multipart/mixed")),
            ]
        );
    }

    #[test]
    fn a_declared_boundary_on_a_part_its_sender_frames_is_reported_as_ignored() {
        let slot = |schema: Value, content_type: &str| {
            json!({ "multipart/mixed": {
                "schema": { "type": "array", "prefixItems": [schema] },
                "prefixEncoding": [{ "contentType": content_type }]
            } })
        };
        let by_name = |schema: Value, content_type: &str| {
            json!({ "multipart/form-data": {
                "schema": { "type": "object", "properties": { "digest": schema } },
                "encoding": { "digest": { "contentType": content_type } }
            } })
        };
        let binary = || json!({ "type": "string", "format": "binary" });
        let operations = [
            (
                "unconstrained",
                slot(json!({}), "multipart/mixed; boundary=x"),
            ),
            ("upload", slot(binary(), "multipart/mixed; Boundary=x")),
            (
                "byteList",
                slot(binary(), "image/png, multipart/mixed; boundary=x"),
            ),
            (
                "textList",
                slot(
                    json!({ "type": "string" }),
                    "text/plain, multipart/related; boundary=x",
                ),
            ),
            ("byName", by_name(json!({}), "multipart/mixed; boundary=x")),
            // An upload's nesting is ignored, so its multipart media type stays the caller's bytes.
            (
                "nestedUpload",
                json!({ "multipart/mixed": {
                    "schema": { "type": "array", "prefixItems": [binary()] },
                    "prefixEncoding": [{ "contentType": "multipart/mixed; boundary=x", "prefixEncoding": [{}] }]
                } }),
            ),
            // A boundary on a type other than multipart is sent as declared, and one on a multipart type without a boundary parameter says nothing to ignore.
            ("text", slot(json!({}), "text/plain; boundary=x")),
            ("bare", slot(binary(), "multipart/mixed; type=a")),
        ];
        let message = |label: &str, media: &str, sender: &str| {
            format!(
                "multipart part {label} declares a boundary parameter on its media type '{media}', which is ignored: the {sender} names the boundary its bytes use in the part's contentType"
            )
        };
        let ignored = |diagnostics: &[ReportedDiagnostic]| {
            diagnostics
                .iter()
                .filter(|(code, ..)| code == CODE_MULTIPART_BOUNDARY_IGNORED)
                .map(|(_, severity, pointer, message)| {
                    (*severity, pointer.clone(), message.clone())
                })
                .collect::<Vec<_>>()
        };
        let pointer = |id: &str, rest: &str| {
            format!("/paths/~1{id}/post/requestBody/content/multipart~1{rest}")
        };
        let (_, diagnostics) = positional_bodies(&operation_document(&operations));
        assert_eq!(
            ignored(&diagnostics),
            [
                (
                    "unconstrained",
                    "mixed/prefixEncoding/0",
                    "0",
                    "multipart/mixed; boundary=x"
                ),
                (
                    "upload",
                    "mixed/prefixEncoding/0",
                    "0",
                    "multipart/mixed; Boundary=x"
                ),
                (
                    "byteList",
                    "mixed/prefixEncoding/0",
                    "0",
                    "multipart/mixed; boundary=x"
                ),
                (
                    "textList",
                    "mixed/prefixEncoding/0",
                    "0",
                    "multipart/related; boundary=x"
                ),
                (
                    "byName",
                    "form-data/encoding/digest",
                    "'digest'",
                    "multipart/mixed; boundary=x"
                ),
                (
                    "nestedUpload",
                    "mixed/prefixEncoding/0",
                    "0",
                    "multipart/mixed; boundary=x"
                ),
            ]
            .map(|(id, rest, label, media)| (
                Severity::Warning,
                pointer(id, rest),
                message(label, media, "sender")
            ))
        );

        // Before OpenAPI 3.2 only an upload is the caller's bytes under its multipart media type; a value part is sent under the type as declared, boundary included.
        let mut earlier = operation_document(&[
            ("upload", by_name(binary(), "multipart/mixed; boundary=x")),
            (
                "value",
                by_name(json!({ "type": "string" }), "multipart/mixed; boundary=x"),
            ),
        ]);
        for version in ["3.0.3", "3.1.0"] {
            earlier["openapi"] = json!(version);
            let (_, diagnostics) = positional_bodies(&earlier);
            assert_eq!(
                ignored(&diagnostics),
                [(
                    Severity::Warning,
                    pointer("upload", "form-data/encoding/digest"),
                    message("'digest'", "multipart/mixed; boundary=x", "sender")
                )],
                "{version}"
            );
        }

        // A response part the server frames is reported the same way, naming the server.
        let response = |version: &str, content: Value| {
            json!({
                "openapi": version,
                "info": { "title": "t", "version": "1" },
                "paths": { "/r": { "get": {
                    "operationId": "read",
                    "responses": { "200": { "description": "ok", "content": content } }
                } } }
            })
        };
        let (_, diagnostics) = response_plans(&response(
            "3.2.0",
            slot(json!({}), "text/plain, multipart/mixed; boundary=x"),
        ));
        assert_eq!(
            ignored(&diagnostics),
            [(
                Severity::Warning,
                "/paths/~1r/get/responses/200/content/multipart~1mixed/prefixEncoding/0".to_owned(),
                message("0", "multipart/mixed; boundary=x", "server")
            )]
        );
        let (_, diagnostics) = response_plans(&response(
            "3.2.0",
            by_name(json!({ "type": "string" }), "multipart/mixed; boundary=x"),
        ));
        assert_eq!(
            ignored(&diagnostics),
            [(
                Severity::Warning,
                "/paths/~1r/get/responses/200/content/multipart~1form-data/encoding/digest"
                    .to_owned(),
                message("'digest'", "multipart/mixed; boundary=x", "server")
            )]
        );
        // Before OpenAPI 3.2 a form-data response's Encoding Object is not read, so no declared boundary reaches a part.
        for version in ["3.0.3", "3.1.0"] {
            let (_, diagnostics) = response_plans(&response(
                version,
                by_name(binary(), "multipart/mixed; boundary=x"),
            ));
            assert_eq!(ignored(&diagnostics), [], "{version}");
        }
    }

    #[test]
    fn nesting_a_request_part_cannot_take_is_reported() {
        let slot = |schema: Value, encoding: Value| {
            json!({ "multipart/mixed": {
                "schema": { "type": "array", "prefixItems": [schema] },
                "prefixEncoding": [encoding]
            } })
        };
        let document = operation_document(&[
            (
                "notArray",
                slot(
                    json!({ "type": "string" }),
                    json!({ "contentType": "multipart/mixed", "itemEncoding": {} }),
                ),
            ),
            (
                "composed",
                slot(
                    json!({ "oneOf": [{ "type": "array" }, { "type": "string" }] }),
                    json!({ "contentType": "multipart/mixed", "prefixEncoding": [{}] }),
                ),
            ),
            (
                "binary",
                slot(
                    json!({ "type": "string", "format": "binary" }),
                    json!({ "contentType": "multipart/mixed", "prefixEncoding": [{}], "itemEncoding": {} }),
                ),
            ),
            (
                "list",
                slot(
                    json!({ "type": "array" }),
                    json!({ "contentType": "multipart/mixed, application/json", "prefixEncoding": [{}] }),
                ),
            ),
            (
                "range",
                slot(
                    json!({ "type": "array" }),
                    json!({ "contentType": "multipart/*", "prefixEncoding": [{}] }),
                ),
            ),
            (
                "boundary",
                slot(
                    json!({ "type": "array", "prefixItems": [{ "type": "string" }] }),
                    json!({ "contentType": "multipart/mixed; boundary=abc", "prefixEncoding": [{}] }),
                ),
            ),
            // A nested part's header is checked as an outer part's is, and its own nesting is reported at its level.
            (
                "deep",
                slot(
                    json!({ "type": "array", "prefixItems": [{ "type": "string" }, { "type": "string" }] }),
                    json!({ "contentType": "multipart/mixed", "prefixEncoding": [
                        { "headers": { "X-Data": { "schema": { "type": "object" } } } },
                        { "contentType": "multipart/mixed", "prefixEncoding": [{}] }
                    ] }),
                ),
            ),
            // A by-name field of form data, a nested form-data property, and an array-modelled slot are diagnosed alike.
            (
                "form",
                json!({ "multipart/form-data": {
                    "schema": { "type": "object", "properties": {
                        "nested": { "type": "object", "properties": { "inner": { "type": "string" } } }
                    } },
                    "encoding": { "nested": {
                        "contentType": "multipart/form-data",
                        "encoding": { "inner": { "contentType": "multipart/mixed", "prefixEncoding": [{}] } }
                    } }
                } }),
            ),
            (
                "arrayForm",
                json!({ "multipart/form-data": {
                    "schema": { "type": "array", "prefixItems": [
                        { "type": "object", "properties": { "file": { "type": "string" } } }
                    ] },
                    "prefixEncoding": [{ "contentType": "multipart/mixed", "prefixEncoding": [{}] }]
                } }),
            ),
            // A nested array-modelled form data reports by its slot's name, or by position for a caller-named slot, and an item that names no part leaves the part not nested.
            (
                "nestedFormSlots",
                slot(
                    json!({ "type": "array",
                        "prefixItems": [{ "type": "object", "properties": { "a": { "type": "string" } } }],
                        "items": { "type": "object", "additionalProperties": { "type": "string" }, "maxProperties": 1 } }),
                    json!({ "contentType": "multipart/form-data",
                        "prefixEncoding": [{ "contentType": "multipart/mixed", "prefixEncoding": [{}] }],
                        "itemEncoding": { "contentType": "multipart/mixed", "prefixEncoding": [{}] } }),
                ),
            ),
            (
                "nestedFormUnnamed",
                slot(
                    json!({ "type": "array", "prefixItems": [{ "type": "object", "properties": { "a": {}, "b": {} } }] }),
                    json!({ "contentType": "multipart/form-data",
                        "prefixEncoding": [{ "contentType": "multipart/mixed", "prefixEncoding": [{}] }] }),
                ),
            ),
            // Nested by-name `encoding` alone is reported too.
            (
                "encodingOnly",
                json!({ "multipart/form-data": {
                    "schema": { "type": "object", "properties": { "strForm": { "type": "string" } } },
                    "encoding": { "strForm": { "contentType": "multipart/form-data", "encoding": { "a": {} } } }
                } }),
            ),
            // One nested Encoding Object serves both slots, and its header is reported once.
            (
                "shared",
                json!({ "multipart/mixed": {
                    "schema": { "type": "array", "prefixItems": [
                        { "type": "array", "prefixItems": [{ "type": "string" }] },
                        { "type": "array", "prefixItems": [{ "type": "string" }] }
                    ] },
                    "itemEncoding": { "contentType": "multipart/mixed", "prefixEncoding": [
                        { "headers": { "X-Shared": { "schema": { "type": "array" } } } }
                    ] }
                } }),
            ),
            // No nested fields, no nesting to report: the part is carried as bytes (`CODE_MULTIPART_PART_UNFRAMED`).
            (
                "plain",
                slot(
                    json!({ "type": "string" }),
                    json!({ "contentType": "multipart/mixed" }),
                ),
            ),
        ]);
        let (_, diagnostics) = positional_bodies(&document);
        let nesting = diagnostics
            .iter()
            .filter(|(code, ..)| {
                [
                    CODE_POSITIONAL_ENCODING_IGNORED,
                    CODE_MULTIPART_BOUNDARY_IGNORED,
                    CODE_PART_HEADER_NEVER_EMITTED,
                ]
                .contains(&code.as_str())
            })
            .map(|(code, severity, pointer, message)| {
                (code.as_str(), *severity, pointer.as_str(), message.as_str())
            })
            .collect::<Vec<_>>();
        let pointer = |id: &str, rest: &str| {
            format!("/paths/~1{id}/post/requestBody/content/multipart~1{rest}")
        };
        let not_array = "the value it carries is not an array schema, so its nested parts are not ordered by position";
        let media_choice =
            "its contentType is not one concrete multipart media type, so the part is not nested";
        let (p_not_array, p_composed, p_binary, p_list, p_range, p_boundary) = (
            pointer("notArray", "mixed/prefixEncoding/0"),
            pointer("composed", "mixed/prefixEncoding/0"),
            pointer("binary", "mixed/prefixEncoding/0"),
            pointer("list", "mixed/prefixEncoding/0"),
            pointer("range", "mixed/prefixEncoding/0"),
            pointer("boundary", "mixed/prefixEncoding/0"),
        );
        let (p_header, p_deep, p_form, p_array_form) = (
            pointer(
                "deep",
                "mixed/prefixEncoding/0/prefixEncoding/0/headers/X-Data",
            ),
            pointer("deep", "mixed/prefixEncoding/0/prefixEncoding/1"),
            pointer("form", "form-data/encoding/nested/encoding/inner"),
            pointer("arrayForm", "form-data/prefixEncoding/0"),
        );
        let p_form_named = pointer("nestedFormSlots", "mixed/prefixEncoding/0/prefixEncoding/0");
        let p_form_caller = pointer("nestedFormSlots", "mixed/prefixEncoding/0/itemEncoding");
        let p_encoding_only = pointer("encodingOnly", "form-data/encoding/strForm");
        let p_form_unnamed = pointer("nestedFormUnnamed", "mixed/prefixEncoding/0");
        let p_shared = pointer(
            "shared",
            "mixed/itemEncoding/prefixEncoding/0/headers/X-Shared",
        );
        let ignored = |fields: &str, verb: &str, label: &str, reason: &str| {
            format!("nested {fields} on multipart part {label} {verb} ignored: {reason}")
        };
        let expected = vec![
            (
                CODE_POSITIONAL_ENCODING_IGNORED,
                ignored("itemEncoding", "is", "0", not_array),
                p_not_array.as_str(),
            ),
            (
                CODE_POSITIONAL_ENCODING_IGNORED,
                ignored(
                    "prefixEncoding",
                    "is",
                    "0",
                    "the value it carries is an array only through allOf, oneOf or anyOf, which nesting by position does not resolve",
                ),
                p_composed.as_str(),
            ),
            (
                CODE_POSITIONAL_ENCODING_IGNORED,
                ignored(
                    "prefixEncoding and itemEncoding",
                    "are",
                    "0",
                    "the part is a binary upload, so it is sent as the caller's bytes, not nested",
                ),
                p_binary.as_str(),
            ),
            (
                CODE_POSITIONAL_ENCODING_IGNORED,
                ignored("prefixEncoding", "is", "0", media_choice),
                p_list.as_str(),
            ),
            (
                CODE_POSITIONAL_ENCODING_IGNORED,
                ignored("prefixEncoding", "is", "0", media_choice),
                p_range.as_str(),
            ),
            (
                CODE_MULTIPART_BOUNDARY_IGNORED,
                "multipart part 0 declares a boundary parameter on its nested media type 'multipart/mixed; boundary=abc', which is ignored: the multipart encoder sends the boundary its own bytes use".to_owned(),
                p_boundary.as_str(),
            ),
            (
                CODE_PART_HEADER_NEVER_EMITTED,
                "multipart part header 'X-Data' is never emitted: its schema admits an object or an array, which a header value cannot carry".to_owned(),
                p_header.as_str(),
            ),
            (
                CODE_POSITIONAL_ENCODING_IGNORED,
                ignored("prefixEncoding", "is", "1", not_array),
                p_deep.as_str(),
            ),
            (
                CODE_POSITIONAL_ENCODING_IGNORED,
                ignored("prefixEncoding", "is", "'inner'", not_array),
                p_form.as_str(),
            ),
            (
                CODE_POSITIONAL_ENCODING_IGNORED,
                ignored("prefixEncoding", "is", "'file'", not_array),
                p_array_form.as_str(),
            ),
            (
                CODE_POSITIONAL_ENCODING_IGNORED,
                ignored("prefixEncoding", "is", "'a'", not_array),
                p_form_named.as_str(),
            ),
            (
                CODE_POSITIONAL_ENCODING_IGNORED,
                ignored("prefixEncoding", "is", "1", not_array),
                p_form_caller.as_str(),
            ),
            (
                CODE_POSITIONAL_ENCODING_IGNORED,
                ignored(
                    "prefixEncoding",
                    "is",
                    "0",
                    "item 0 of its array-modelled multipart/form-data value is not an object with exactly one property, which names the part, so the part is not nested",
                ),
                p_form_unnamed.as_str(),
            ),
            (
                CODE_POSITIONAL_ENCODING_IGNORED,
                ignored("encoding", "is", "'strForm'", not_array),
                p_encoding_only.as_str(),
            ),
            (
                CODE_PART_HEADER_NEVER_EMITTED,
                "multipart part header 'X-Shared' is never emitted: its schema admits an object or an array, which a header value cannot carry".to_owned(),
                p_shared.as_str(),
            ),
        ];
        assert_eq!(
            nesting,
            expected
                .iter()
                .map(|(code, message, pointer)| (
                    *code,
                    Severity::Warning,
                    *pointer,
                    message.as_str()
                ))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_part_before_3_2_never_nests() {
        // Parsing already drops nested fields before OpenAPI 3.2 (OASTS2201), so the gate is checked on an Encoding Object that carries them anyway.
        let part = EncodingObject {
            content_type: Some(vec!["multipart/mixed".to_owned()]),
            headers: Vec::new(),
            style: None,
            explode: None,
            allow_reserved: false,
            allow_reserved_explicit: false,
            encodings: Vec::new(),
            prefix_encodings: vec![EncodingObject {
                content_type: None,
                headers: Vec::new(),
                style: None,
                explode: None,
                allow_reserved: false,
                allow_reserved_explicit: false,
                encodings: Vec::new(),
                prefix_encodings: Vec::new(),
                item_encoding: None,
                source: SourceRef::default(),
            }],
            item_encoding: None,
            source: SourceRef::default(),
        };
        let schema = SchemaNode::Any {
            meta: SchemaMeta::default(),
        };
        assert!(matches!(
            nested_media(&schema, Some(&part), OasVersion::V3_1),
            NestedMedia::Plain
        ));
        assert!(matches!(
            nested_media(&schema, Some(&part), OasVersion::V3_2),
            NestedMedia::Nests(..)
        ));
    }

    #[test]
    fn a_form_data_field_declaring_a_multipart_content_type_before_3_2_keeps_its_plan() {
        let document = json!({
            "openapi": "3.1.1",
            "info": { "title": "t", "version": "1" },
            "paths": { "/form": { "post": {
                "operationId": "sendForm",
                "requestBody": { "content": { "multipart/form-data": {
                    "schema": { "type": "object", "properties": {
                        "tuple": { "type": "array", "prefixItems": [{ "type": "string" }] }
                    } },
                    "encoding": { "tuple": { "contentType": "multipart/mixed" } }
                } } },
                "responses": { "204": { "description": "ok" } }
            } } }
        });
        let (bodies, _) = positional_bodies(&document);
        assert_eq!(body_outline(bodies["sendForm"].as_ref()), "{tuple: json}");
    }

    /// A response part as its payload kind, or, for a nested part, an outline of its own parts; `[]` marks a part repeated by name.
    fn shape_outline(shape: &MultipartResponseShape) -> String {
        let value = match &shape.nested {
            Some(plan) => response_plan_outline(plan),
            None => shape.payload.as_str().to_owned(),
        };
        if shape.repeated {
            format!("{value}[]")
        } else {
            value
        }
    }

    fn response_plan_outline(plan: &MultipartResponsePlan) -> String {
        match plan {
            MultipartResponsePlan::Named(plan) => format!(
                "{{{}}}",
                plan.parts
                    .iter()
                    .map(|part| format!("{}: {}", part.name, shape_outline(&part.shape)))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            MultipartResponsePlan::Positional(plan) => {
                let part = |part: &PositionalResponsePart| {
                    let naming = match &part.naming {
                        PartNaming::Unnamed => String::new(),
                        PartNaming::Named(name) => format!("{name}="),
                        PartNaming::Caller => "*=".to_owned(),
                    };
                    format!("{naming}{}", shape_outline(&part.shape))
                };
                let mut slots = plan
                    .prefix
                    .iter()
                    .enumerate()
                    .map(|(index, slot)| {
                        if index < plan.required {
                            part(slot)
                        } else {
                            format!("{}?", part(slot))
                        }
                    })
                    .collect::<Vec<_>>();
                slots.extend(plan.rest.iter().map(|rest| format!("...{}", part(rest))));
                format!("[{}]", slots.join(", "))
            }
            MultipartResponsePlan::Stream { slot, .. } => {
                format!("stream<{}>", shape_outline(&slot.shape))
            }
        }
    }

    #[test]
    fn a_nested_multipart_response_part_decodes_by_its_own_parts() {
        let slot = |schema: Value, encoding: Value| {
            json!({ "multipart/mixed": {
                "schema": { "type": "array", "prefixItems": [schema], "items": false },
                "prefixEncoding": [encoding]
            } })
        };
        let document = response_document(
            "3.2.0",
            &[
                // OAS 3.2 §4.15.4.10, with its XML part's schema a string: both tuples leave later parts open, and those decode by their own Content-Type.
                (
                    "readBundle",
                    json!({ "multipart/mixed": {
                        "schema": {
                            "type": "array",
                            "prefixItems": [
                                { "type": "array" },
                                { "type": "array", "prefixItems": [{ "type": "string" }, { "type": "string" }, {}] }
                            ]
                        },
                        "prefixEncoding": [
                            {},
                            { "contentType": "multipart/mixed", "prefixEncoding": [
                                { "contentType": "application/xml" }, {}, { "contentType": "image/png" }
                            ] }
                        ]
                    } }),
                ),
                (
                    "readForm",
                    json!({ "multipart/form-data": {
                        "schema": { "type": "object", "properties": {
                            "bundles": { "type": "array", "items": { "type": "array", "prefixItems": [{ "type": "object" }, { "type": "string" }] } }
                        } },
                        "encoding": { "bundles": { "contentType": "multipart/mixed", "prefixEncoding": [{}, { "contentType": "text/plain" }] } }
                    } }),
                ),
                (
                    "readNestedForm",
                    slot(
                        json!({ "type": "object", "properties": { "a": { "type": "string" } } }),
                        json!({ "contentType": "multipart/form-data", "encoding": { "a": { "contentType": "text/plain" } } }),
                    ),
                ),
                (
                    "readNestedArrayForm",
                    slot(
                        json!({ "type": "array", "prefixItems": [{ "type": "object", "properties": { "a": { "type": "string" } } }], "items": {} }),
                        json!({ "contentType": "multipart/form-data", "prefixEncoding": [{}] }),
                    ),
                ),
                (
                    "readNestedUnnamed",
                    slot(
                        json!({ "type": "array", "prefixItems": [{ "type": "object", "properties": { "a": {}, "b": {} } }] }),
                        json!({ "contentType": "multipart/form-data", "prefixEncoding": [{}] }),
                    ),
                ),
                // An unconstrained value nests, its parts decoded by their own Content-Type past `prefixEncoding`.
                (
                    "readUnconstrained",
                    slot(
                        json!({}),
                        json!({ "contentType": "multipart/mixed", "prefixEncoding": [{}, { "contentType": "image/png" }] }),
                    ),
                ),
                // `format: binary` is a string on a response, which does not nest.
                (
                    "readBinary",
                    slot(
                        json!({ "type": "string", "format": "binary" }),
                        json!({ "contentType": "multipart/mixed", "prefixEncoding": [{}] }),
                    ),
                ),
                (
                    "readList",
                    slot(
                        json!({ "type": "array" }),
                        json!({ "contentType": "multipart/mixed, application/json", "itemEncoding": {} }),
                    ),
                ),
            ],
        );
        let (plans, diagnostics) = response_plans(&document);
        let outline = |id: &str| {
            response_plan_outline(plans[id].multipart.as_ref().expect("a multipart response"))
        };
        assert_eq!(
            outline("readBundle"),
            "[json, [text, text, binary, ...wire], ...wire]"
        );
        assert_eq!(outline("readForm"), "{bundles: [json, text, ...wire][]}");
        assert_eq!(outline("readNestedForm"), "[{a: text}]");
        assert_eq!(outline("readNestedArrayForm"), "[[a=text, ...*=wire]]");
        assert_eq!(outline("readNestedUnnamed"), "[json]");
        assert_eq!(outline("readUnconstrained"), "[[wire?, binary?, ...wire]]");
        assert_eq!(outline("readBinary"), "[text]");
        assert_eq!(outline("readList"), "[json]");
        let pointer = |id: &str| {
            format!("/paths/~1{id}/get/responses/200/content/multipart~1mixed/prefixEncoding/0")
        };
        assert_eq!(
            diagnostics,
            vec![
                (
                    CODE_POSITIONAL_ENCODING_IGNORED.to_owned(),
                    Severity::Warning,
                    pointer("readNestedUnnamed"),
                    "nested prefixEncoding on multipart part 0 is ignored: item 0 of its array-modelled multipart/form-data value is not an object with exactly one property, which names the part, so the part is not nested".to_owned()
                ),
                (
                    CODE_POSITIONAL_ENCODING_IGNORED.to_owned(),
                    Severity::Warning,
                    pointer("readBinary"),
                    "nested prefixEncoding on multipart part 0 is ignored: the value it carries is not an array schema, so its nested parts are not ordered by position".to_owned()
                ),
                (
                    CODE_POSITIONAL_ENCODING_IGNORED.to_owned(),
                    Severity::Warning,
                    pointer("readList"),
                    "nested itemEncoding on multipart part 0 is ignored: its contentType is not one concrete multipart media type, so the part is not nested".to_owned()
                ),
            ]
        );
    }

    /// A one-operation document of `version` whose `multipart/form-data` request body and 200 response both carry `properties`, with `encoding` on both, and `Obj` an object schema with an integer `a`.
    fn form_parts_document(version: &str, properties: Value, encoding: Value) -> Value {
        let media = json!({ "multipart/form-data": {
            "schema": { "type": "object", "properties": properties },
            "encoding": encoding
        } });
        json!({
            "openapi": version,
            "info": { "title": "t", "version": "1" },
            "paths": { "/parts": { "post": {
                "operationId": "sendParts",
                "requestBody": { "required": true, "content": media.clone() },
                "responses": { "200": { "description": "ok", "content": media } }
            } } },
            "components": { "schemas": {
                "Obj": { "type": "object", "properties": { "a": { "type": "integer" } } }
            } }
        })
    }

    /// The request part plans and the response part shapes of `form_parts_document`'s operation, by part name, and every diagnostic the client model reported.
    fn form_part_plans(
        document: &Value,
    ) -> (
        std::collections::BTreeMap<String, FormFieldPlan>,
        std::collections::BTreeMap<String, MultipartResponseShape>,
        Vec<ReportedDiagnostic>,
    ) {
        let (bodies, diagnostics) = positional_bodies(document);
        let Some(Some(BodyPlan::Multipart { fields, .. })) = bodies.get("sendParts") else {
            panic!("a multipart/form-data body by name: {bodies:#?}");
        };
        let requests = fields
            .iter()
            .map(|field| (field.name.clone(), field.clone()))
            .collect();
        let (plans, _) = response_plans(document);
        let responses = plans["sendParts"]
            .multipart
            .as_ref()
            .and_then(MultipartResponsePlan::as_named)
            .expect("a multipart/form-data response by name")
            .parts
            .iter()
            .map(|part| (part.name.clone(), part.shape.clone()))
            .collect();
        (requests, responses, diagnostics)
    }

    #[test]
    fn a_part_admitting_only_objects_arrays_or_null_defaults_to_json() {
        let obj = || json!({ "$ref": "#/components/schemas/Obj" });
        for version in ["3.0.4", "3.1.2", "3.2.0"] {
            let nullable_object = if version == "3.0.4" {
                json!({ "allOf": [obj()], "nullable": true })
            } else {
                json!({ "oneOf": [obj(), { "type": "null" }] })
            };
            let nullable_count = if version == "3.0.4" {
                json!({ "type": "integer", "nullable": true })
            } else {
                json!({ "type": ["integer", "null"] })
            };
            let document = form_parts_document(
                version,
                json!({
                    "nullableObject": nullable_object,
                    "objectOrList": { "anyOf": [
                        { "type": "object", "properties": { "a": { "type": "integer" } } },
                        { "type": "array", "items": { "type": "integer" } }
                    ] },
                    "nullableCount": nullable_count
                }),
                json!({}),
            );
            let (requests, responses, diagnostics) = form_part_plans(&document);
            let sent = requests
                .iter()
                .map(|(name, field)| {
                    let (values, payloads, _, _) = part_media_summary(field);
                    (name.as_str(), values, payloads, field.wrapper.wrapped)
                })
                .collect::<Vec<_>>();
            assert_eq!(
                sent,
                vec![
                    (
                        "nullableCount",
                        strings(&["text/plain"]),
                        vec![PayloadKind::Text],
                        false
                    ),
                    (
                        "nullableObject",
                        strings(&["application/json"]),
                        vec![PayloadKind::Json],
                        false
                    ),
                    (
                        "objectOrList",
                        strings(&["application/json"]),
                        vec![PayloadKind::Json],
                        false
                    ),
                ],
                "{version}"
            );
            let received = responses
                .iter()
                .map(|(name, shape)| (name.as_str(), shape.payload, shape.decoded))
                .collect::<Vec<_>>();
            assert_eq!(
                received,
                vec![
                    (
                        "nullableCount",
                        MultipartResponsePayload::Text,
                        PartDecodedType::WithoutNull
                    ),
                    (
                        "nullableObject",
                        MultipartResponsePayload::Json,
                        PartDecodedType::Schema
                    ),
                    (
                        "objectOrList",
                        MultipartResponsePayload::Json,
                        PartDecodedType::Schema
                    ),
                ],
                "{version}"
            );
            assert_eq!(diagnostics, vec![], "{version}");
        }
    }

    /// How a request part is sent, as one line: by value with its text and JSON media, its listed media and payloads, or styled, with its wrapper, whether it is an upload and the scalar its text carries.
    fn sent_summary(field: &FormFieldPlan) -> String {
        match &field.serialization {
            FieldSerializationPlan::ByValue { media, .. } => format!(
                "by-value {} | {} wrapped={} scalar={:?}",
                media.text, media.json, field.wrapper.wrapped, field.scalar
            ),
            FieldSerializationPlan::Content { media, .. } => format!(
                "{:?} {:?} wrapped={} upload={} scalar={:?}",
                media.values,
                media.payloads,
                field.wrapper.wrapped,
                media.binary_upload,
                field.scalar
            ),
            FieldSerializationPlan::Style { .. } => format!("styled scalar={:?}", field.scalar),
        }
    }

    /// How a response part decodes, as one line: its payload, the media it selects among, the scalar its text carries and its decoded type.
    fn received_summary(shape: &MultipartResponseShape) -> String {
        format!(
            "{} {:?} scalar={:?} decoded={:?}",
            shape.payload.as_str(),
            shape.selected,
            shape.scalar,
            shape.decoded
        )
    }

    #[test]
    fn a_part_admitting_a_scalar_and_an_object_is_sent_and_decoded_by_its_value() {
        let obj = || json!({ "$ref": "#/components/schemas/Obj" });
        let mixed = || json!({ "anyOf": [{ "type": "integer" }, obj()] });
        for version in ["3.0.4", "3.1.2", "3.2.0"] {
            let nullable_mixed = if version == "3.0.4" {
                json!({ "anyOf": [{ "type": "integer" }, obj()], "nullable": true })
            } else {
                json!({ "anyOf": [{ "type": "integer" }, obj(), { "type": "null" }] })
            };
            let mut properties = json!({
                "mixed": mixed(),
                "flags": { "anyOf": [
                    { "type": "boolean" },
                    { "type": "array", "items": { "type": "integer" } }
                ] },
                "words": { "anyOf": [{ "type": "string" }, obj()] },
                "either": { "anyOf": [{ "type": "integer" }, { "type": "boolean" }, obj()] },
                "nullableMixed": nullable_mixed,
                "mixedList": { "type": "array", "items": mixed() },
                "declaredText": mixed(),
                "declaredTextList": mixed(),
                "declaredRange": mixed(),
                "declaredList": mixed(),
                "declaredImage": mixed(),
                "typelessEnum": { "enum": [1, { "a": 1 }] }
            });
            let mut encoding = json!({
                "declaredText": { "contentType": "text/csv" },
                "declaredTextList": { "contentType": "text/plain, text/csv" },
                "declaredRange": { "contentType": "text/*" },
                "declaredList": { "contentType": "text/plain, application/json" },
                "declaredImage": { "contentType": "image/png" }
            });
            if version != "3.0.4" {
                properties["multiType"] = json!({ "type": ["integer", "object"] });
                properties["styled"] = mixed();
                encoding["styled"] = json!({ "style": "form" });
            }
            let document = form_parts_document(version, properties, encoding);
            let (requests, responses, diagnostics) = form_part_plans(&document);
            let sent = requests
                .iter()
                .map(|(name, field)| format!("{name}: {}", sent_summary(field)))
                .collect::<Vec<_>>();
            let received = responses
                .iter()
                .map(|(name, shape)| format!("{name}: {}", received_summary(shape)))
                .collect::<Vec<_>>();
            let by_value = |text: &str, scalar: &str| {
                format!("by-value {text} | application/json wrapped=false scalar={scalar}")
            };
            let mut expected_sent = vec![
                "declaredImage: [\"image/png\"] [Text] wrapped=false upload=false scalar=None"
                    .to_owned(),
                "declaredList: [\"text/plain\", \"application/json\"] [Text, Json] wrapped=true upload=false scalar=None".to_owned(),
                "declaredRange: [\"text/*\"] [Text] wrapped=true upload=false scalar=None".to_owned(),
                format!("declaredText: {}", by_value("text/csv", "Some(Number)")),
                "declaredTextList: [\"text/plain\", \"text/csv\"] [Text, Text] wrapped=true upload=false scalar=None".to_owned(),
                format!("either: {}", by_value("text/plain", "Some(NumberOrBoolean)")),
                format!("flags: {}", by_value("text/plain", "Some(Boolean)")),
                format!("mixed: {}", by_value("text/plain", "Some(Number)")),
                format!("mixedList: {}", by_value("text/plain", "Some(Number)")),
                format!("nullableMixed: {}", by_value("text/plain", "Some(Number)")),
                // OpenAPI 3.0 has no absent-type row, so a typeless `enum` is a value; 3.1 and later send it as bytes.
                format!("typelessEnum: {}", by_value("text/plain", "Some(Number)")),
                format!("words: {}", by_value("text/plain", "None")),
            ];
            if version != "3.0.4" {
                expected_sent.insert(
                    9,
                    "multiType: [\"text/plain\"] [Text] wrapped=false upload=false scalar=None"
                        .to_owned(),
                );
                expected_sent.insert(11, "styled: styled scalar=None".to_owned());
                expected_sent[12] = "typelessEnum: [\"application/octet-stream\"] [Binary] wrapped=false upload=true scalar=None".to_owned();
            }
            assert_eq!(sent, expected_sent, "{version}");
            let selected = |text: &str, scalar: &str| {
                format!(
                    "selected [(\"{text}\", Text), (\"application/json\", Json)] scalar={scalar} decoded=Schema"
                )
            };
            let plain = |scalar: &str| selected("text/plain", scalar);
            // Before OpenAPI 3.2 a response part's Encoding Object is not read.
            let declared = |text: &str| {
                if version == "3.2.0" {
                    selected(text, "Some(Number)")
                } else {
                    plain("Some(Number)")
                }
            };
            let mut expected_received = vec![
                if version == "3.2.0" {
                    "declaredImage: text [] scalar=None decoded=Schema".to_owned()
                } else {
                    format!("declaredImage: {}", plain("Some(Number)"))
                },
                format!("declaredList: {}", plain("Some(Number)")),
                format!("declaredRange: {}", declared("text/*")),
                format!("declaredText: {}", declared("text/csv")),
                if version == "3.2.0" {
                    "declaredTextList: selected [(\"text/plain\", Text), (\"text/csv\", Text), (\"application/json\", Json)] scalar=Some(Number) decoded=Schema".to_owned()
                } else {
                    format!("declaredTextList: {}", plain("Some(Number)"))
                },
                format!("either: {}", plain("Some(NumberOrBoolean)")),
                format!("flags: {}", plain("Some(Boolean)")),
                format!("mixed: {}", plain("Some(Number)")),
                format!("mixedList: {}", plain("Some(Number)")),
                format!("nullableMixed: {}", plain("Some(Number)")),
                format!("typelessEnum: {}", plain("Some(Number)")),
                format!("words: {}", plain("None")),
            ];
            if version != "3.0.4" {
                expected_received.insert(
                    9,
                    "multiType: text [] scalar=None decoded=Schema".to_owned(),
                );
                expected_received.insert(11, format!("styled: {}", plain("Some(Number)")));
            }
            assert_eq!(received, expected_received, "{version}");
            assert_eq!(diagnostics, vec![], "{version}");
        }
    }

    #[test]
    fn an_openapi_3_2_part_admitting_a_scalar_and_an_object_is_sent_and_decoded_by_its_value_in_every_shape()
     {
        let obj = || json!({ "$ref": "#/components/schemas/Obj" });
        let mixed = || json!({ "anyOf": [{ "type": "integer" }, obj()] });
        let flags = || json!({ "anyOf": [{ "type": "boolean" }, { "type": "array", "items": { "type": "integer" } }] });
        let positional = json!({ "multipart/mixed": {
            "schema": { "type": "array", "prefixItems": [mixed(), mixed()], "items": flags() },
            "prefixEncoding": [
                { "contentType": "text/csv" },
                { "contentType": "text/plain, text/csv" }
            ]
        } });
        let stream = json!({ "multipart/mixed": { "itemSchema": mixed() } });
        let listed_stream = json!({ "multipart/mixed": {
            "itemSchema": mixed(),
            "itemEncoding": { "contentType": "text/plain, text/csv" }
        } });
        let form_data = json!({ "multipart/form-data": {
            "schema": { "type": "array", "prefixItems": [
                { "type": "object", "properties": { "mixed": mixed() } }
            ], "items": false }
        } });
        let nested = json!({ "multipart/form-data": {
            "schema": { "type": "object", "properties": {
                "bundle": { "type": "array", "prefixItems": [mixed()], "items": false }
            } },
            "encoding": { "bundle": {
                "contentType": "multipart/mixed",
                "prefixEncoding": [{}]
            } }
        } });
        let mut document = operation_document(&[
            ("sendPositional", positional.clone()),
            ("sendStream", stream.clone()),
            ("sendListedStream", listed_stream.clone()),
            ("sendFormData", form_data.clone()),
            ("sendNested", nested.clone()),
        ]);
        document["components"] = json!({ "schemas": {
            "Obj": { "type": "object", "properties": { "a": { "type": "integer" } } }
        } });
        for (id, content) in [
            ("sendPositional", positional),
            ("sendStream", stream),
            ("sendListedStream", listed_stream),
            ("sendFormData", form_data),
            ("sendNested", nested),
        ] {
            document["paths"][format!("/{id}")]["post"]["responses"] =
                json!({ "200": { "description": "ok", "content": content } });
        }
        let (bodies, diagnostics) = positional_bodies(&document);
        let positional_sent = |parts: &PositionalPartsPlan| {
            parts
                .prefix
                .iter()
                .chain(&parts.rest)
                .map(|part| sent_summary(&part.value))
                .collect::<Vec<_>>()
        };
        let sent = |id: &str| match bodies[id].as_ref() {
            Some(BodyPlan::PositionalMultipart { parts, .. }) => positional_sent(parts),
            Some(BodyPlan::MultipartSequence { part, .. }) => vec![sent_summary(&part.value)],
            Some(BodyPlan::Multipart { fields, .. }) => match &fields[0].nested {
                Some(NestedPartsPlan::Positional(parts)) => positional_sent(parts),
                other => panic!("{other:#?}"),
            },
            other => panic!("{other:#?}"),
        };
        let by_value = |text: &str, scalar: &str| {
            format!("by-value {text} | application/json wrapped=false scalar={scalar}")
        };
        // A list leaves the media to the caller's wrapper.
        let listed =
            "[\"text/plain\", \"text/csv\"] [Text, Text] wrapped=true upload=false scalar=None";
        assert_eq!(
            sent("sendPositional"),
            [
                by_value("text/csv", "Some(Number)"),
                listed.to_owned(),
                by_value("text/plain", "Some(Boolean)")
            ]
        );
        assert_eq!(sent("sendStream"), [by_value("text/plain", "Some(Number)")]);
        assert_eq!(sent("sendListedStream"), [listed]);
        assert_eq!(
            sent("sendFormData"),
            [by_value("text/plain", "Some(Number)")]
        );
        assert_eq!(sent("sendNested"), [by_value("text/plain", "Some(Number)")]);
        assert_eq!(diagnostics, vec![]);
        let (plans, diagnostics) = response_plans(&document);
        let received = |id: &str| -> Vec<String> {
            match plans[id].multipart.as_ref() {
                Some(MultipartResponsePlan::Positional(plan)) => plan
                    .prefix
                    .iter()
                    .chain(&plan.rest)
                    .map(|part| received_summary(&part.shape))
                    .collect(),
                Some(MultipartResponsePlan::Stream { slot, converts, .. }) => {
                    vec![format!(
                        "{} converts={converts}",
                        received_summary(&slot.shape)
                    )]
                }
                Some(MultipartResponsePlan::Named(plan)) => match &plan.parts[0].shape.nested {
                    Some(MultipartResponsePlan::Positional(nested)) => nested
                        .prefix
                        .iter()
                        .map(|part| received_summary(&part.shape))
                        .collect(),
                    other => panic!("{other:#?}"),
                },
                other => panic!("{other:#?}"),
            }
        };
        let selected = |text: &str, scalar: &str| {
            format!(
                "selected [(\"{text}\", Text), (\"application/json\", Json)] scalar={scalar} decoded=Schema"
            )
        };
        let listed = "selected [(\"text/plain\", Text), (\"text/csv\", Text), (\"application/json\", Json)] scalar=Some(Number) decoded=Schema";
        assert_eq!(
            received("sendPositional"),
            [
                selected("text/csv", "Some(Number)"),
                listed.to_owned(),
                selected("text/plain", "Some(Boolean)")
            ]
        );
        assert_eq!(
            received("sendListedStream"),
            [format!("{listed} converts=true")]
        );
        assert_eq!(
            received("sendStream"),
            [format!(
                "{} converts=true",
                selected("text/plain", "Some(Number)")
            )]
        );
        assert_eq!(
            received("sendFormData"),
            [selected("text/plain", "Some(Number)")]
        );
        assert_eq!(
            received("sendNested"),
            [selected("text/plain", "Some(Number)")]
        );
        assert_eq!(diagnostics, vec![]);
    }

    #[test]
    fn a_response_part_admitting_only_objects_or_null_keeps_decoding_as_json_under_text_media() {
        let nullable_object =
            || json!({ "oneOf": [{ "$ref": "#/components/schemas/Obj" }, { "type": "null" }] });
        let document = form_parts_document(
            "3.2.0",
            json!({ "listed": nullable_object(), "text": nullable_object() }),
            json!({
                "listed": { "contentType": "text/plain, application/json" },
                "text": { "contentType": "text/plain" }
            }),
        );
        let (plans, diagnostics) = response_plans(&document);
        let parts = plans["sendParts"]
            .multipart
            .as_ref()
            .and_then(MultipartResponsePlan::as_named)
            .expect("a multipart/form-data response by name")
            .parts
            .iter()
            .map(|part| format!("{}: {}", part.name, received_summary(&part.shape)))
            .collect::<Vec<_>>();
        assert_eq!(
            parts,
            [
                "listed: json [] scalar=None decoded=Schema",
                "text: json [] scalar=None decoded=Schema"
            ]
        );
        let ignored = |name: &str| {
            (
                CODE_RESPONSE_PART_CONTENT_TYPE_IGNORED.to_owned(),
                Severity::Warning,
                format!(
                    "/paths/~1parts/post/responses/200/content/multipart~1form-data/encoding/{name}"
                ),
                format!(
                    "multipart response part '{name}' declares contentType \"text/plain\", but its schema admits no string, so the part decodes as json instead"
                ),
            )
        };
        assert_eq!(diagnostics, vec![ignored("listed"), ignored("text")]);
    }
}
