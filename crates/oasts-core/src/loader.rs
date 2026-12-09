//! OpenAPI document loading and reference resolution.

use core::fmt::NumBuffer;

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::str::FromStr;
use std::sync::Arc;

use foldhash::{HashMap, HashMapExt, HashSet, HashSetExt};
use serde::de::{MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use sha2::{Digest, Sha256};
use url::Url;

use crate::config::{INTEGRITY_PREFIX, ResolvedConfig, without_credentials};
use crate::diag::{Diagnostic, DiagnosticSink, Severity};
use crate::inputs::InputRecorder;
use crate::ir::{FIXED_METHODS, OasVersion, QUERY_METHOD};
use crate::locate::{Locator, locate_in};
use crate::parse::{
    ConvertedSide, detect_version, looks_like_uri_reference, self_requires_v3_2,
    unsupported_version, version_mismatch,
};
use crate::source::{
    DocumentSource, FetchPolicy, FetchStep, FetcherHandle, RemoteFetcher, SourceHandle, is_rooted,
};
use crate::swagger2::forward_map::ForwardMap;
use crate::swagger2::graph_pass::{self, Admitted};
use crate::swagger2::pointer_map::PointerMap;
use crate::swagger2::{self, OriginPointers};
use crate::yaml::parse_yaml_document_value;

const CODE_DOCUMENT_IO: &str = "OASTS1003";
const CODE_REF_ESCAPE: &str = "OASTS2001";
const CODE_NON_UNICODE_PATH: &str = "OASTS2002";
const CODE_DOCUMENT_PARSE: &str = "OASTS2003";
const CODE_INVALID_REFERENCE: &str = "OASTS2004";
pub(crate) const CODE_POINTER: &str = "OASTS2005";
const CODE_NON_SCHEMA_CYCLE: &str = "OASTS2006";
const CODE_EXTENSION_FALLBACK: &str = "OASTS2007";
/// An OpenAPI 3.2 `$self` that is not a string URI reference, or that carries a fragment.
const CODE_INVALID_SELF: &str = "OASTS2008";
const CODE_MAX_DOCUMENT_BYTES: &str = "OASTS2011";
const CODE_MAX_TOTAL_BYTES: &str = "OASTS2012";
const CODE_MAX_DOCUMENTS: &str = "OASTS2013";
const CODE_MAX_REF_DEPTH: &str = "OASTS2014";
const CODE_REMOTE_UNAUTHORIZED: &str = "OASTS2021";
const CODE_REMOTE_UNPINNED: &str = "OASTS2022";
const CODE_REMOTE_INTEGRITY: &str = "OASTS2023";
const CODE_REMOTE_RETRIEVAL: &str = "OASTS2024";
const CODE_REMOTE_UNAVAILABLE: &str = "OASTS2025";
const CODE_LOCAL_FROM_RETRIEVED: &str = "OASTS2026";
const CODE_ID_CLAIMS_PINNED: &str = "OASTS2027";
const CODE_DUPLICATE_RESOURCE: &str = "OASTS2028";
const CODE_UNUSED_PIN: &str = "OASTS2029";
const SERDE_JSON_NUMBER_TOKEN: &str = "$serde_json::private::Number";
/// Percent-encoding writes uppercase hex, which is what `percent_encoding` emits.
pub(crate) const HEX_DIGITS: &[u8; 16] = b"0123456789ABCDEF";

/// Stable index of a document within one graph.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct DocId(pub(crate) usize);

impl DocId {
    /// The entry document, which is always the first one admitted.
    const ENTRY: Self = Self(0);

    /// Returns the graph-local numeric index.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0
    }
}

/// Where a reference was written, which bounds what it is allowed to reach.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Origin {
    /// The configured entry, or a document the document source read.
    Local,
    /// A document retrieved over the network.
    Retrieved,
}

/// The document an identifier scan is walking, and what it may claim.
///
/// Bundled because every field is invariant across the whole recursion: only the value, the
/// pointer, the walk context and the base URI change as it descends.
#[derive(Clone, Copy)]
struct AnchorScan<'a> {
    doc_id: DocId,
    source_id: &'a str,
    claims: ResourceClaims<'a>,
    /// Whether the compile reads `itemSchema` as a schema; see [`reads_item_schema`].
    item_schema: bool,
}

/// What a document may claim as a schema resource identity.
///
/// `$id` is a claim, not a fact, and the registry answers `$ref`s from claims without reading
/// anything. That is correct for a bundled document and catastrophic for a pinned one: a claim on
/// a pinned URI would substitute the claimant for the document the configuration pinned, with no
/// request made and no digest checked.
#[derive(Clone, Copy)]
struct ResourceClaims<'a> {
    /// URIs `remote.integrity` pins to particular bytes.
    pinned: &'a BTreeMap<String, String>,
    /// The URI this document was itself retrieved from, which it may of course claim.
    own_uri: Option<&'a str>,
    /// The canonical path this document was itself read from, which it may claim under any spelling.
    own_file: Option<&'a Path>,
    /// Where documents are read from, which says whether a claimed local file is one.
    source: &'a SourceHandle,
    /// The roots a local file has to lie under to be read at all.
    workspace_root: &'a Path,
    allow_roots: &'a [AllowRoot],
    /// The documents already retrieved, none of which a later document may claim to be.
    loaded_uris: &'a HashMap<String, DocId>,
}

/// Where a document came from, and the identity its references resolve against.
///
/// A retrieved document keeps the URI that was *requested*, never the one a redirect landed on.
/// The digest in `remote.integrity` pins the bytes; pinning the base URI alongside them is what
/// makes the compile a function of the declared input, because a base that moved under a redirect
/// would re-point every relative reference in the document without the pinned bytes changing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DocumentLocation {
    /// A canonical absolute path, as the document source reports it.
    File(PathBuf),
    /// The URI a document was retrieved from.
    Remote(Url),
}

impl DocumentLocation {
    /// What a reference written in this document is allowed to reach.
    const fn origin(&self) -> Origin {
        match self {
            Self::File(_) => Origin::Local,
            Self::Remote(_) => Origin::Retrieved,
        }
    }

    /// The URI this document was retrieved from, if it was.
    fn retrieved_from(&self) -> Option<&str> {
        match self {
            Self::File(_) => None,
            Self::Remote(url) => Some(url.as_str()),
        }
    }

    /// The retrieval URI relative references resolve against.
    fn retrieval_url(&self) -> Result<Url, String> {
        match self {
            Self::File(path) => file_url(path),
            Self::Remote(url) => Ok(url.clone()),
        }
    }

    /// The local path, when the document came from one.
    #[must_use]
    pub fn as_path(&self) -> Option<&Path> {
        match self {
            Self::File(path) => Some(path),
            Self::Remote(_) => None,
        }
    }

    /// The final path segment without its extension, which names things derived from a document.
    #[must_use]
    pub fn file_stem(&self) -> Option<&str> {
        match self {
            Self::File(path) => path.file_stem().and_then(OsStr::to_str),
            Self::Remote(url) => split_extension(last_segment(url)?).0.into(),
        }
    }

    /// The extension naming the document's serialization, if it has one.
    fn extension(&self) -> Option<&str> {
        match self {
            Self::File(path) => path.extension().and_then(OsStr::to_str),
            Self::Remote(url) => split_extension(last_segment(url)?).1,
        }
    }
}

/// The last non-empty path segment of `url`, which is where a file name would be.
fn last_segment(url: &Url) -> Option<&str> {
    url.path_segments()?.rfind(|segment| !segment.is_empty())
}

/// Splits `name` into its stem and extension the way `Path` would.
fn split_extension(name: &str) -> (&str, Option<&str>) {
    match name.rsplit_once('.') {
        // A leading dot makes a hidden name, not an extension.
        Some((stem, extension)) if !stem.is_empty() => (stem, Some(extension)),
        _ => (name, None),
    }
}

/// One parsed document and its source identity.
#[derive(Clone, Debug)]
pub struct Document {
    pub id: DocId,
    pub location: DocumentLocation,
    pub source_id: String,
    pub value: Value,
    /// Digest of the source bytes, taken at load; the bytes themselves are not
    /// retained — everything downstream needs only the parsed value and this hash.
    pub sha256: [u8; 32],
    /// Length of the source bytes, taken at load beside the digest, so a later re-read can refuse a file that changed before opening it.
    pub byte_len: u64,
    /// The OpenAPI line the root declares. `None` when the root is not an OpenAPI Object, and for an entry document whose `openapi` field is missing, not a string or unsupported, which the parser reports. A converted Swagger 2.0 document declares `3.0.4`, so it reads as 3.0.
    pub oas_version: Option<OasVersion>,
    /// The URI an OpenAPI 3.2 root's `$self` assigns the document, resolved against its retrieval URI. It replaces the retrieval URI as the base for every relative reference in the document, and names the document as a resource.
    pub self_uri: Option<Url>,
    /// What the document's bytes declared, which decides whether `value` is the tree they hold or one converted from it.
    pub origin: DocumentOrigin,
}

/// What a document's bytes declared.
#[derive(Clone, Debug)]
pub enum DocumentOrigin {
    /// An OpenAPI document or a document of schemas, read as written.
    OpenApi,
    /// A Swagger 2.0 document, read as the OpenAPI 3.0 tree it converts to.
    Swagger2(Box<Swagger2Origin>),
    /// A document of schemas a Swagger 2.0 document reads, whose Swagger 2.0 schema keywords were rewritten where they stand.
    Swagger2Fragment(FragmentOrigin),
}

/// How a rewritten document of schemas relates to the bytes it came from.
#[derive(Clone, Debug)]
pub struct FragmentOrigin {
    /// Maps each key the rewrite renamed or synthesized to the key it came from, and every other pointer to itself.
    pub(crate) reverse: Arc<PointerMap>,
}

/// How a converted Swagger 2.0 document relates to the bytes it came from.
#[derive(Clone, Debug)]
pub struct Swagger2Origin {
    /// Maps every pointer into the converted tree to the 2.0 node it came from, shared with every compile stage that reports at those pointers.
    pub(crate) reverse: Arc<PointerMap>,
    /// Maps every pointer into the 2.0 document to where the converted tree holds that node, for references from other documents, which are written in 2.0 vocabulary.
    pub(crate) forward: ForwardMap,
}

impl DocumentOrigin {
    /// Rewrites the pointer of a diagnostic raised inside this document to the node the user wrote.
    ///
    /// A pointer that does not resolve is left as it is, because it is always one the user wrote: the converter rewrites a reference only when its 2.0 target exists, restores it as written when the conversion removed that target, and reports and drops one whose 2.0 target is missing itself.
    fn translate(&self, diagnostic: &mut Diagnostic) {
        if let Some(reverse) = self.reverse()
            && diagnostic.code != CODE_POINTER
        {
            swagger2::translate(diagnostic, reverse);
        }
    }

    /// The map from pointers into the tree as read back to the nodes the user wrote, for a document whose tree differs from its bytes.
    pub(crate) const fn reverse(&self) -> Option<&Arc<PointerMap>> {
        match self {
            Self::OpenApi => None,
            Self::Swagger2(origin) => Some(&origin.reverse),
            Self::Swagger2Fragment(origin) => Some(&origin.reverse),
        }
    }
}

impl Document {
    /// Moves the target of a reference from another document into a converted Swagger 2.0 document onto the node the converted tree holds there.
    ///
    /// Such a reference is written in 2.0 vocabulary, such as `other.yaml#/definitions/Pet`, while one that names its own document by fragment was rewritten by the conversion already, and a plain-name fragment names an anchor, so both are left alone.
    /// A target the conversion dropped, or one whose image names nothing, is reported at the pointer the reference wrote.
    fn forwarded(
        &self,
        reference: &str,
        url: &Url,
        target: NodeLocation,
    ) -> Result<NodeLocation, Diagnostic> {
        let DocumentOrigin::Swagger2(origin) = &self.origin else {
            return Ok(target);
        };
        let names_this_document = reference.is_empty() || reference.starts_with('#');
        let pointer_fragment = url
            .fragment()
            .is_none_or(|fragment| fragment.is_empty() || fragment.starts_with('/'));
        if names_this_document || !pointer_fragment {
            return Ok(target);
        }
        let image = match origin.forward.image(&target.json_pointer) {
            Some(image) if image == target.json_pointer => return Ok(target),
            Some(image) => Some(image.into_owned()),
            None => None,
        };
        match image {
            Some(json_pointer) if evaluate_pointer(&self.value, &json_pointer).is_ok() => {
                Ok(NodeLocation {
                    doc_id: target.doc_id,
                    json_pointer,
                })
            }
            _ => Err(input_error(
                CODE_POINTER,
                format!("JSON Pointer '{}' does not resolve", target.json_pointer),
                Some(&self.source_id),
                Some(&target.json_pointer),
            )),
        }
    }

    /// The base URI relative references in this document resolve against: its `$self` when it declares one, otherwise its retrieval URI.
    pub(crate) fn base_uri(&self) -> Result<Url, String> {
        self.self_uri
            .clone()
            .map_or_else(|| self.location.retrieval_url(), Ok)
    }
}

/// Why a document could not join the graph, which decides where a referenced one's failure is reported.
#[derive(Debug)]
enum LoadFailure {
    /// The document was refused, could not be obtained, or would push the graph past a limit, so the failure is reported at the `$ref` that asked for it.
    Retrieval(Diagnostic),
    /// The document's own bytes or contents are at fault, so the failure is reported against that document, at the position inside it that the diagnostic names.
    Content(Diagnostic),
}

impl From<LoadFailure> for Diagnostic {
    fn from(failure: LoadFailure) -> Self {
        match failure {
            LoadFailure::Retrieval(diagnostic) | LoadFailure::Content(diagnostic) => diagnostic,
        }
    }
}

/// Location of a resolved node in the document graph.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct NodeLocation {
    pub doc_id: DocId,
    pub json_pointer: String,
}

type AnchorRegistry = HashMap<(String, String), NodeLocation>;

/// Every identifier the schema resources in a graph declare.
///
/// The three dynamic maps are ordered, not hashed: the dynamic-reference analysis *iterates* them
/// to count how many resources declare one anchor name, and an iteration order that varies between
/// runs would make generated output vary with it. `anchors` stays a `HashMap` because it is only
/// ever point-queried.
#[derive(Clone, Debug, Default)]
struct IdentifierRegistry {
    /// Keyed `(resource base URI, anchor name)`, populated by both `$anchor` and `$dynamicAnchor`
    /// — a `$dynamicAnchor` also creates an ordinary plain-name fragment, so `$ref: "#name"` finds
    /// it. The reverse does not hold: a plain `$anchor` is never eligible for dynamic resolution.
    anchors: AnchorRegistry,
    /// Keyed `(anchor name, resource base URI)` — name first so all resources declaring one name
    /// form a contiguous range.
    dynamic_anchors: BTreeMap<(String, String), NodeLocation>,
    /// Resource base URI -> the schema object carrying `$recursiveAnchor: true`.
    recursive_anchors: BTreeMap<String, NodeLocation>,
    /// Resource base URI -> the schema resource root declared by `$id`.
    resources: BTreeMap<String, NodeLocation>,
    /// The local files claims have named since the builder last took them, whose appearing or disappearing changes whether those claims stand.
    named_files: Vec<PathBuf>,
}

/// What a `$dynamicRef` or `$recursiveRef` can be lowered to, decided at load time.
///
/// Dynamic resolution is only genuinely dynamic when two or more schema *resources* declare the
/// same anchor — a resource being something `$id` creates. Every other shape collapses to a single
/// target that no evaluation path can change, which is why the compiler can lower most of these
/// keywords to an ordinary reference instead of refusing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DynamicResolution {
    /// Exactly one schema object is the target on every evaluation path.
    Pinned(NodeLocation),
    /// The bookending condition failed, so the keyword behaves exactly like `$ref`.
    Plain,
    /// Two or more schema resources declare the anchor, so the target depends on the path taken
    /// through the schema and no single schema can stand in for it.
    PathDependent { declaring_resources: usize },
    /// A `$recursiveRef` whose initial target is the document root of an OpenAPI document — the
    /// OpenAPI Object, which is not a schema.
    NonSchemaRoot,
}

/// Semantic position in which a reference appeared.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PositionKind {
    Schema,
    NonSchema,
}

/// A `$ref` edge retained without flattening either endpoint.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReferenceEdge {
    pub from: NodeLocation,
    pub to: NodeLocation,
    pub reference: String,
    pub position: PositionKind,
}

/// Borrowed resolved node handle.
#[derive(Clone, Debug)]
pub struct Node<'a> {
    pub doc_id: DocId,
    pub json_pointer: String,
    pub value: &'a Value,
}

#[derive(Clone, Debug)]
struct AllowRoot {
    canonical_path: PathBuf,
}

/// Parsed local documents plus their retained reference edges.
#[derive(Clone, Debug)]
pub struct DocumentGraph {
    source: SourceHandle,
    documents: Vec<Document>,
    path_to_id: HashMap<PathBuf, DocId>,
    uri_to_id: HashMap<String, DocId>,
    identifiers: IdentifierRegistry,
    entry_id: DocId,
    edges: Vec<ReferenceEdge>,
    workspace_root: PathBuf,
    allow_roots: Vec<AllowRoot>,
    max_ref_depth: u64,
}

impl DocumentGraph {
    /// Releases the graph, keeping only where to read each local document again to find the positions its diagnostics name.
    pub(crate) fn into_locator(self) -> Locator {
        Locator::new(&mut self.documents.into_iter())
    }

    /// The reverse map of every converted document, by source id; empty when nothing was converted.
    pub(crate) fn origin_pointers(&self) -> OriginPointers {
        self.documents
            .iter()
            .filter_map(|document| {
                let reverse = document.origin.reverse()?;
                Some((document.source_id.as_str().into(), Arc::clone(reverse)))
            })
            .collect()
    }

    /// Returns the entry document.
    #[must_use]
    pub fn entry(&self) -> &Document {
        &self.documents[self.entry_id.0]
    }

    /// Returns a document by graph-local ID.
    #[must_use]
    pub fn document(&self, id: DocId) -> Option<&Document> {
        self.documents.get(id.0)
    }

    /// Returns all documents in graph insertion order.
    #[must_use]
    pub fn documents(&self) -> &[Document] {
        &self.documents
    }

    /// Returns the configured maximum number of reference hops.
    #[must_use]
    pub const fn max_ref_depth(&self) -> u64 {
        self.max_ref_depth
    }

    /// Returns the node at `json_pointer` inside `doc_id` without re-resolving
    /// a reference URI, for callers that already hold a resolved target.
    #[must_use]
    pub fn node_at(&self, doc_id: DocId, json_pointer: &str) -> Option<Node<'_>> {
        let document = self.document(doc_id)?;
        let value = evaluate_pointer(&document.value, json_pointer).ok()?;
        Some(Node {
            doc_id,
            json_pointer: json_pointer.to_owned(),
            value,
        })
    }

    /// Returns retained reference edges.
    #[must_use]
    pub fn edges(&self) -> &[ReferenceEdge] {
        &self.edges
    }

    /// Resolves a reference against one document's retrieval URI.
    pub fn resolve(&self, base_doc: DocId, reference: &str) -> Result<Node<'_>, Diagnostic> {
        self.resolve_from(base_doc, "", reference)
    }

    /// Resolves a reference written at `json_pointer` against the base URI in force *there*.
    ///
    /// The difference from [`Self::resolve`] is the `$id` chain. `$id` "identifies a schema
    /// resource with its canonical URI" and "the absolute-URI also serves as the base URI for
    /// relative URI-references in keywords within the schema resource" (2020-12 §8.2.1) — so a
    /// reference inside an `$id`-bearing subtree resolves against that `$id`, not against the file
    /// the subtree happens to live in.
    ///
    /// Identity is checked before retrieval: a URI naming a schema resource already in the graph is
    /// answered from the resource registry and never reaches the filesystem. That is what lets a
    /// bundled document carry an absolute `$id` without it being read as a request to fetch a
    /// remote document. The path-authorization boundary is untouched — it still guards every
    /// resolution that does reach the filesystem.
    pub fn resolve_from(
        &self,
        base_doc: DocId,
        json_pointer: &str,
        reference: &str,
    ) -> Result<Node<'_>, Diagnostic> {
        let Some(base_document) = self.document(base_doc) else {
            return Err(missing_document_error(base_doc));
        };
        let base = self.schema_base_at(base_doc, json_pointer)?;
        let target_url = resolve_identity_uri(
            &base,
            reference,
            Some(&base_document.source_id),
            Some(json_pointer),
        )?;
        if let Some(target) = registered_anchor_location(
            &target_url,
            &self.identifiers.anchors,
            Some(&base_document.source_id),
            None,
        )? {
            return self.node_from_location(target);
        }
        if let Some(root) = registered_resource(&self.identifiers, &target_url) {
            let within = pointer_from_url(&target_url, Some(&base_document.source_id), None)?;
            return self.node_from_location(NodeLocation {
                doc_id: root.doc_id,
                json_pointer: format!("{}{within}", root.json_pointer),
            });
        }
        let target_id = if reference.starts_with('#') {
            base_doc
        } else {
            let retrieval = retrieval_from_url(
                &target_url,
                base_document.location.origin(),
                Some(&base_document.source_id),
                None,
            )?;
            let located = match &retrieval {
                Retrieval::File(target_path) => {
                    let canonical = self.source.canonicalize(target_path).map_err(|error| {
                        io_error(
                            CODE_DOCUMENT_IO,
                            format!("failed to canonicalize referenced document: {error}"),
                            Some(&base_document.source_id),
                            None,
                        )
                    })?;
                    authorize_path(&canonical, &self.workspace_root, &self.allow_roots).map_err(
                        |message| {
                            input_error(
                                CODE_REF_ESCAPE,
                                message,
                                Some(&base_document.source_id),
                                None,
                            )
                        },
                    )?;
                    self.path_to_id.get(&canonical).copied()
                }
                Retrieval::Remote(url) => self.uri_to_id.get(url.as_str()).copied(),
            };
            let Some(target_id) = located else {
                return Err(io_error(
                    CODE_DOCUMENT_IO,
                    format!(
                        "referenced document '{}' is not part of the loaded graph",
                        retrieval.display()
                    ),
                    Some(&base_document.source_id),
                    None,
                ));
            };
            target_id
        };
        let target_document = &self.documents[target_id.0];
        let target = pointer_or_anchor(
            &rebased_on_self(target_document, &target_url),
            target_id,
            &self.identifiers.anchors,
            Some(&base_document.source_id),
            None,
        )?;
        let target = target_document.forwarded(reference, &target_url, target)?;
        self.node_from_location(target)
    }

    /// Resolves a `$dynamicRef` written at `json_pointer` to what it can be lowered to.
    ///
    /// JSON Schema 2020-12 §8.2.3.2: the value is first resolved against the current base URI, and
    /// only *"if the initially resolved starting point URI includes a fragment that was created by
    /// the `$dynamicAnchor` keyword"* does the dynamic walk happen at all — *"otherwise, its
    /// behavior is identical to `$ref`"*. That condition is decidable at load time, and when it
    /// holds, the walk's answer is fixed unless two or more resources declare the same name.
    pub fn resolve_dynamic_ref(
        &self,
        base_doc: DocId,
        json_pointer: &str,
        reference: &str,
    ) -> Result<DynamicResolution, Diagnostic> {
        let base = self.schema_base_at(base_doc, json_pointer)?;
        let source_id = self
            .document(base_doc)
            .map(|document| document.source_id.as_str());
        let target_url = resolve_identity_uri(&base, reference, source_id, Some(json_pointer))?;
        let target_url = self.rebased_by_location(&target_url);
        let Some(fragment) = target_url.fragment() else {
            return Ok(DynamicResolution::Plain);
        };
        // A JSON Pointer fragment, or none at all, cannot have been created by `$dynamicAnchor`.
        if fragment.is_empty() || fragment.starts_with('/') {
            return Ok(DynamicResolution::Plain);
        }
        let name = percent_decode(fragment).map_err(|message| {
            input_error(
                CODE_INVALID_REFERENCE,
                message,
                source_id,
                Some(json_pointer),
            )
        })?;
        let resource = resource_base_uri(&target_url);
        let Some(pinned) = self
            .identifiers
            .dynamic_anchors
            .get(&(name.clone(), resource))
        else {
            // Bookending fails: the initial target is a plain `$anchor`, or nothing. Identical
            // to `$ref`, and the caller lowers it through the ordinary reference path.
            return Ok(DynamicResolution::Plain);
        };
        Ok(self.pin_or_defer(self.resources_declaring(&name), pinned))
    }

    /// Resolves a `$recursiveRef: "#"` written at `json_pointer`.
    ///
    /// JSON Schema 2019-09 §8.2.4.2.1 resolves `"#"` against the current base URI and then examines
    /// *that* schema for `$recursiveAnchor`. Because the keyword's value is restricted to `"#"`,
    /// the initial target is always a schema *resource root* — so an anchor sitting anywhere else
    /// can never arm the mechanism, and in an OpenAPI document with no `$id` the root reached this
    /// way is the OpenAPI Object rather than a schema at all.
    pub fn resolve_recursive_ref(
        &self,
        base_doc: DocId,
        json_pointer: &str,
    ) -> Result<DynamicResolution, Diagnostic> {
        let base = self.schema_base_at(base_doc, json_pointer)?;
        let resource = resource_base_uri(&base);
        // No `$id` governs this position when the base names no resource, or names a document through its `$self`; either way the resource is the whole document.
        // In an OpenAPI document that root is the OpenAPI Object — a known non-schema, which §9.4.2 leaves as undefined behaviour rather than a resolvable target.
        // `schema_base_at` above already indexed this document, and a registered resource names a loaded one, so both IDs are known good.
        let root = self
            .identifiers
            .resources
            .get(&resource)
            .cloned()
            .unwrap_or(NodeLocation {
                doc_id: base_doc,
                json_pointer: String::new(),
            });
        if root.json_pointer.is_empty()
            && is_openapi_root(root.doc_id, &self.documents[root.doc_id.0].value)
        {
            return Ok(DynamicResolution::NonSchemaRoot);
        }
        let armed = self
            .node_at(root.doc_id, &root.json_pointer)
            .and_then(|node| node.value.get("$recursiveAnchor").and_then(Value::as_bool))
            .unwrap_or(false);
        if !armed {
            // "in the absence of $recursiveAnchor ... $recursiveRef's behavior is identical to
            // that of $ref."
            return Ok(DynamicResolution::Plain);
        }
        Ok(self.pin_or_defer(self.identifiers.recursive_anchors.len(), &root))
    }

    /// `url` moved onto the `$self` of the document it locates by where that document was read from, so an anchor in it is looked up under the URI the document keys it by.
    fn rebased_by_location<'url>(&self, url: &'url Url) -> Cow<'url, Url> {
        if registered_resource(&self.identifiers, url).is_some() {
            return Cow::Borrowed(url);
        }
        let located = match url.scheme() {
            "file" => file_path_from_url(url).and_then(|path| {
                let canonical = self.source.canonicalize(&path).unwrap_or(path);
                self.path_to_id.get(&canonical).copied()
            }),
            _ => {
                let mut document = url.clone();
                document.set_fragment(None);
                self.uri_to_id.get(document.as_str()).copied()
            }
        };
        match located {
            Some(id) => rebased_on_self(&self.documents[id.0], url),
            None => Cow::Borrowed(url),
        }
    }

    /// The base URI in force at a schema node.
    ///
    /// Walking the `$id` chain can only change the answer if some `$id` exists, and a document
    /// that declares none — which is nearly all of them — always answers with its own file URI.
    /// Checking the resource registry first keeps the common case free of the walk.
    fn schema_base_at(&self, doc_id: DocId, json_pointer: &str) -> Result<Url, Diagnostic> {
        if self.identifiers.resources.is_empty() {
            // Indexed directly, exactly as `base_at` below would: a graph-local ID always names a
            // loaded document, and a second fallible lookup would only add a branch nothing can
            // reach.
            let document = &self.documents[doc_id.0];
            return document.base_uri().map_err(|message| {
                input_error(
                    CODE_INVALID_REFERENCE,
                    message,
                    Some(&document.source_id),
                    Some(json_pointer),
                )
            });
        }
        base_at(&self.documents, doc_id, json_pointer, PositionKind::Schema)
    }

    /// Counts the schema resources declaring one `$dynamicAnchor` name.
    ///
    /// The map is keyed name-first precisely so this is a contiguous range scan.
    fn resources_declaring(&self, name: &str) -> usize {
        self.identifiers
            .dynamic_anchors
            .range((name.to_owned(), String::new())..)
            .take_while(|((anchor, _), _)| anchor == name)
            .count()
    }

    /// One declaring resource means the dynamic-scope walk has one candidate and therefore one
    /// answer, whatever path evaluation took to get here; more than one means the answer genuinely
    /// depends on that path.
    ///
    /// Deliberately conservative: it does not ask whether a second declaring resource can actually
    /// reach this keyword, so it defers some references that a reachability analysis would pin.
    /// Erring this way can only refuse work, never mis-resolve it.
    fn pin_or_defer(&self, declaring_resources: usize, pinned: &NodeLocation) -> DynamicResolution {
        if declaring_resources <= 1 {
            DynamicResolution::Pinned(pinned.clone())
        } else {
            DynamicResolution::PathDependent {
                declaring_resources,
            }
        }
    }

    fn node_from_location(&self, target: NodeLocation) -> Result<Node<'_>, Diagnostic> {
        let target_document = &self.documents[target.doc_id.0];
        let value =
            evaluate_pointer(&target_document.value, &target.json_pointer).map_err(|message| {
                input_error(
                    CODE_POINTER,
                    message,
                    Some(&target_document.source_id),
                    Some(&target.json_pointer),
                )
            })?;
        Ok(Node {
            doc_id: target.doc_id,
            json_pointer: target.json_pointer,
            value,
        })
    }

    /// Returns sorted logical source IDs and raw SHA-256 digests.
    #[must_use]
    pub fn source_tuples(&self) -> Vec<(String, [u8; 32])> {
        let mut tuples = self
            .documents
            .iter()
            .map(|document| (document.source_id.clone(), document.sha256))
            .collect::<Vec<_>>();
        tuples.sort_unstable_by(|left, right| left.0.as_bytes().cmp(right.0.as_bytes()));
        tuples
    }
}

/// Loads the configured document graph from the real filesystem, retrieving nothing.
pub fn load_graph(
    config: &ResolvedConfig,
    inputs: &mut InputRecorder,
    sink: &mut DiagnosticSink,
) -> Option<DocumentGraph> {
    load_graph_with_host(config, SourceHandle::Fs, FetcherHandle::None, inputs, sink)
}

/// Loads the configured document graph from `source` and `fetcher`, reporting the first failure.
///
/// Every path is reported to `inputs` as it is reached rather than at the end, because a load that
/// fails still says what it depended on — the documents it had already opened, and the one it
/// could not. A watcher handed only the successful runs' paths would stop watching the directory
/// it is waiting for a fix in.
pub fn load_graph_with_host(
    config: &ResolvedConfig,
    source: SourceHandle,
    fetcher: FetcherHandle,
    inputs: &mut InputRecorder,
    sink: &mut DiagnosticSink,
) -> Option<DocumentGraph> {
    match GraphBuilder::new(config, source, fetcher, inputs) {
        Ok(builder) => builder.build(sink),
        Err(diagnostic) => {
            sink.push(diagnostic);
            None
        }
    }
}

/// The `type` values a Security Scheme Object may declare.
pub(crate) const SECURITY_SCHEME_TYPES: [&str; 5] =
    ["apiKey", "http", "mutualTLS", "oauth2", "openIdConnect"];

/// Whether `value`, found at `json_pointer` of a document, can be the Security Scheme Object a security requirement key names: an object declaring a scheme `type`, or a Reference Object where a component scheme sits, directly at `/components/securitySchemes/<name>` of a document whose root is an OpenAPI Object (`openapi_root`).
///
/// A Reference Object anywhere else, such as a schema that is a `$ref` or a schema property named `securitySchemes`, is not read as a scheme, since following it as one would resolve it outside the position it is written in.
/// An object with a string `$ref` is a Reference Object whatever else it declares, because a Reference Object's other members are ignored.
pub(crate) fn may_name_security_scheme(
    json_pointer: &str,
    value: &Value,
    openapi_root: bool,
) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    if object.get("$ref").is_some_and(Value::is_string) {
        return openapi_root
            && json_pointer
                .strip_prefix("/components/securitySchemes/")
                .is_some_and(|name| !name.contains('/'));
    }
    object
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|kind| SECURITY_SCHEME_TYPES.contains(&kind))
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) enum WalkContext {
    Schema,
    NonSchema,
    /// An Example Object: walked as any other OpenAPI object, except that its example fields hold data, which may look like a `$ref` without being one.
    Example,
    /// A map whose keys are names the document chooses (`paths`, `headers`, `content`, a `components` kind, ...), so a member is the object the map holds whatever its name.
    NonSchemaMap,
    /// An `examples` map: each member is an Example Object.
    ExampleMap,
    /// A `callbacks` map: each member is a Callback Object, itself a map of runtime expressions to Path Item Objects.
    CallbackMap,
    /// A `links` map: each member is a Link Object.
    LinkMap,
    /// A Link Object: walked as any other OpenAPI object, except that its `parameters` and `requestBody` hold data, which may look like a `$ref` without being one.
    Link,
    SchemaMap,
    SchemaArray,
    /// A Swagger 2.0 Parameter or Response Object that a Swagger 2.0 document reads from a document declaring neither `swagger` nor `openapi`: its `$ref` is followed, its `schema` and an object `items` are schemas, its `headers` is a map of Header Objects, and every other member is data, as the Swagger 2.0 conversion reads it.
    Swagger2Object,
    /// The `headers` of such a Swagger 2.0 response: each member is a Header Object, whatever its name.
    Swagger2Headers,
    /// A Swagger 2.0 Header Object, which is never a reference and whose object `items` is a schema.
    Swagger2Header,
    Skip,
}

impl WalkContext {
    const fn position(self) -> PositionKind {
        match self {
            Self::Schema => PositionKind::Schema,
            Self::NonSchema
            | Self::Example
            | Self::NonSchemaMap
            | Self::ExampleMap
            | Self::CallbackMap
            | Self::LinkMap
            | Self::Link
            | Self::SchemaMap
            | Self::SchemaArray
            | Self::Swagger2Object
            | Self::Swagger2Headers
            | Self::Swagger2Header
            | Self::Skip => PositionKind::NonSchema,
        }
    }

    /// Whether an object walked in this context may be a Reference Object, so its `$ref` is followed and its `$ref` and `$id` members are not walked as children.
    pub(crate) const fn reads_references(self) -> bool {
        !matches!(
            self,
            Self::SchemaMap
                | Self::SchemaArray
                | Self::Swagger2Headers
                | Self::Swagger2Header
                | Self::Skip
        )
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct WalkLocation {
    doc_id: DocId,
    json_pointer: Rc<str>,
}

#[derive(Clone, Copy)]
struct WalkPointer<'pointer> {
    doc_id: DocId,
    json_pointer: &'pointer str,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct VisitKey {
    location: WalkLocation,
    context: WalkContext,
    base: Rc<Url>,
}

#[derive(Clone, Debug)]
struct ActiveReference {
    target: NodeLocation,
    position: PositionKind,
}

#[derive(Default)]
struct TraversalState {
    stack: Vec<WalkLocation>,
    active_references: Vec<ActiveReference>,
}

/// What a URI-shaped security requirement key names when the loader reads it.
enum SecurityKeyTarget {
    /// A document in the graph, which may hold the Security Scheme Object the key reaches.
    Read(DocId),
    /// A schema resource or anchor, never a Security Scheme Object.
    Schema,
    /// Nothing read so far.
    Unread,
}

/// A security requirement key whose URI named no document when it was read.
struct PendingSecurityKey {
    target_url: Url,
    ref_depth: u64,
}

struct ResolvedWalkNode<'value> {
    document: &'value Document,
    value: &'value Value,
    doc_id: DocId,
    context: WalkContext,
    base: Rc<Url>,
    ref_depth: u64,
}

struct GraphBuilder<'a> {
    config: &'a ResolvedConfig,
    source: SourceHandle,
    fetcher: FetcherHandle,
    policy: FetchPolicy,
    inputs: &'a mut InputRecorder,
    documents: Vec<Rc<Document>>,
    path_to_id: HashMap<PathBuf, DocId>,
    uri_to_id: HashMap<String, DocId>,
    identifiers: IdentifierRegistry,
    edges: Vec<ReferenceEdge>,
    workspace_root: PathBuf,
    allow_roots: Vec<AllowRoot>,
    total_bytes: u64,
    visited: HashSet<VisitKey>,
    warnings: Vec<Diagnostic>,
    /// Each Swagger 2.0 document as written, with what converting it reported, already at 2.0 pointers.
    swagger2: Vec<Admitted>,
    /// URI-shaped security requirement keys that named no document when they were read, which a document read later may name by its `$self`.
    pending_security_keys: Vec<PendingSecurityKey>,
}

impl<'a> GraphBuilder<'a> {
    fn new(
        config: &'a ResolvedConfig,
        source: SourceHandle,
        fetcher: FetcherHandle,
        inputs: &'a mut InputRecorder,
    ) -> Result<Self, Diagnostic> {
        // The trust roots decide what a `$ref` may reach and how every source id is spelled, so
        // repointing one changes emitted bytes. Recorded before they are resolved, because a root
        // that does not exist yet is exactly the one whose appearance changes the answer.
        inputs.record_directory(&config.workspace_root);
        inputs.record_all_directories(config.local_allow_paths.iter().map(PathBuf::as_path));
        let workspace_root = source
            .canonicalize(&config.workspace_root)
            .map_err(|error| {
                io_error(
                    CODE_DOCUMENT_IO,
                    format!("failed to canonicalize workspaceRoot: {error}"),
                    Some(&config.config_path.to_string_lossy()),
                    Some("/workspaceRoot"),
                )
            })?;
        let mut allow_roots = Vec::with_capacity(config.local_allow_paths.len());
        for (config_index, path) in config.local_allow_paths.iter().enumerate() {
            let canonical_path = source.canonicalize(path).map_err(|error| {
                io_error(
                    CODE_DOCUMENT_IO,
                    format!(
                        "failed to canonicalize local.allowPaths entry {config_index} '{}': {error}",
                        path.display()
                    ),
                    Some(&config.config_path.to_string_lossy()),
                    Some("/local/allowPaths"),
                )
            })?;
            inputs.record_directory(&canonical_path);
            allow_roots.push(AllowRoot { canonical_path });
        }
        inputs.record_directory(&workspace_root);
        Ok(Self {
            config,
            source,
            fetcher,
            policy: FetchPolicy {
                timeout_ms: config.remote.timeout_ms,
                max_bytes: config.limits.max_document_bytes,
            },
            inputs,
            documents: Vec::new(),
            path_to_id: HashMap::new(),
            uri_to_id: HashMap::new(),
            identifiers: IdentifierRegistry::default(),
            edges: Vec::new(),
            workspace_root,
            allow_roots,
            total_bytes: 0,
            visited: HashSet::new(),
            warnings: Vec::new(),
            swagger2: Vec::new(),
            pending_security_keys: Vec::new(),
        })
    }

    /// Loads the graph, reporting every diagnostic inside a converted document at the 2.0 node it came from.
    ///
    /// The conversion's own diagnostics carry 2.0 pointers already, so they are reported first, untranslated, whether the load succeeds or stops.
    /// Once the walk succeeds, each Swagger 2.0 document that reads another document is converted again with the graph in hand.
    fn build(mut self, sink: &mut DiagnosticSink) -> Option<DocumentGraph> {
        let entry_id = match self.load_and_walk() {
            Ok(entry_id) => entry_id,
            Err(mut diagnostic) => {
                let stopped = sink.len();
                self.translate_to_origin(&mut diagnostic);
                // The entry is the first document admitted, so a load that stops before it admitted nothing.
                if let Some(entry) = self.documents.first().map(|document| document.id) {
                    let mut visited = self
                        .visited
                        .iter()
                        .map(|key| (key.location.doc_id, key.location.json_pointer.as_ref()));
                    sink.extend(graph_pass::stopped(
                        &self.documents,
                        std::mem::take(&mut self.swagger2),
                        &self.edges,
                        &mut visited,
                        entry,
                        diagnostic
                            .source_id
                            .as_deref()
                            .zip(diagnostic.json_pointer.as_deref()),
                    ));
                }
                sink.push(diagnostic);
                Locator::new(
                    &mut self
                        .documents
                        .drain(..)
                        .filter_map(|document| Rc::try_unwrap(document).ok()),
                )
                .locate(&self.source, sink.since_mut(stopped));
                return None;
            }
        };
        self.report_unused_pins();
        let mut warnings = std::mem::take(&mut self.warnings);
        for warning in &mut warnings {
            self.translate_to_origin(warning);
        }
        let mut documents = self
            .documents
            .into_iter()
            .map(|document| {
                // Traversal keeps document handles only in stack-local borrows and returns before
                // graph construction takes ownership here.
                Rc::try_unwrap(document).expect("document handles do not escape graph traversal")
            })
            .collect::<Vec<_>>();
        let mut visited = self
            .visited
            .iter()
            .map(|key| (key.location.doc_id, key.location.json_pointer.as_ref()));
        sink.extend(graph_pass::run(
            &mut documents,
            std::mem::take(&mut self.swagger2),
            &self.edges,
            &mut visited,
            entry_id,
        ));
        sink.extend(warnings);
        Some(DocumentGraph {
            source: self.source,
            documents,
            path_to_id: self.path_to_id,
            uri_to_id: self.uri_to_id,
            identifiers: self.identifiers,
            entry_id,
            edges: self.edges,
            workspace_root: self.workspace_root,
            allow_roots: self.allow_roots,
            max_ref_depth: self.config.limits.max_ref_depth,
        })
    }

    /// Loads the entry and walks every reference reachable from it.
    fn load_and_walk(&mut self) -> Result<DocId, Diagnostic> {
        let entry_id = match configured_entry_location(&self.config.input)? {
            Retrieval::File(path) => self.load_document(&path)?,
            Retrieval::Remote(url) => self.load_remote_document(&url)?,
        };
        // Every loaded document stores either a canonical absolute path or the URI it was
        // retrieved from, and both are representable as a retrieval URI.
        let entry_base = self.documents[entry_id.0]
            .base_uri()
            .expect("a loaded document's location is representable as a retrieval URI");
        let mut state = TraversalState::default();
        self.walk_node(
            NodeLocation {
                doc_id: entry_id,
                json_pointer: String::new(),
            },
            WalkContext::NonSchema,
            Rc::new(entry_base),
            0,
            &mut state,
        )?;
        self.follow_pending_security_keys()?;
        Ok(entry_id)
    }

    /// Rewrites the pointer of a diagnostic about a converted document to the node the user wrote; any other is left as it is.
    fn translate_to_origin(&self, diagnostic: &mut Diagnostic) {
        let Some(source_id) = diagnostic.source_id.as_deref() else {
            return;
        };
        if let Some(document) = self
            .documents
            .iter()
            .find(|document| document.source_id == source_id)
        {
            document.origin.translate(diagnostic);
        }
    }

    /// Warns about a pin no document in the graph was retrieved from.
    ///
    /// A pin that nothing consults is dead configuration, and it is dead in one of two ways: the
    /// URI is genuinely unused, or something answered a reference to it without retrieving it. The
    /// second is the shape a substitution takes, so the warning is worth having even though the
    /// substitutions it would have caught are now refused outright.
    fn report_unused_pins(&mut self) {
        for uri in self.config.remote.integrity.keys() {
            if !self.uri_to_id.contains_key(uri) {
                let mut warning = Diagnostic::input(
                    CODE_UNUSED_PIN,
                    format!(
                        "remote.integrity pins '{uri}', which no document in this compile was retrieved from"
                    ),
                )
                .with_source(uri)
                .with_json_pointer("/remote/integrity");
                warning.severity = Severity::Warning;
                self.warnings.push(warning);
            }
        }
    }

    fn load_document(&mut self, requested_path: &Path) -> Result<DocId, LoadFailure> {
        // Resolved file URLs usually produce the same canonical absolute path already stored for
        // the document. Reuse that entry before asking the filesystem to canonicalize every `$ref`.
        if let Some(id) = self.path_to_id.get(requested_path) {
            return Ok(*id);
        }
        // Recorded before the file is known to exist. A `$ref` naming a document nobody has
        // written yet fails here, and the path it named is the one whose appearance fixes it.
        self.inputs.record(requested_path);
        let canonical_path = self.source.canonicalize(requested_path).map_err(|error| {
            LoadFailure::Retrieval(io_error(
                CODE_DOCUMENT_IO,
                format!(
                    "failed to canonicalize document '{}': {error}",
                    requested_path.display()
                ),
                None,
                None,
            ))
        })?;
        self.inputs.record(&canonical_path);
        let source_id = logical_source_id(&canonical_path, &self.workspace_root, &self.allow_roots)
            .map_err(LoadFailure::Retrieval)?;

        if let Some(id) = self.path_to_id.get(&canonical_path) {
            return Ok(*id);
        }

        self.reserve_document(&source_id)
            .map_err(LoadFailure::Retrieval)?;

        // Size limits gate on metadata BEFORE reading, so an oversized target
        // is never buffered into memory just to be rejected.
        let byte_len = document_byte_len(&self.source, &canonical_path, &source_id)
            .map_err(LoadFailure::Retrieval)?;
        let next_total = self.admit_bytes(byte_len, &source_id)?;

        let raw = self.source.read(&canonical_path).map_err(|error| {
            LoadFailure::Retrieval(io_error(
                CODE_DOCUMENT_IO,
                format!("failed to read document '{source_id}': {error}"),
                Some(&source_id),
                None,
            ))
        })?;
        let id = self
            .admit(
                DocumentLocation::File(canonical_path.clone()),
                source_id,
                &raw,
                next_total,
            )
            .map_err(LoadFailure::Content)?;
        self.path_to_id.insert(canonical_path, id);
        Ok(id)
    }

    /// Loads the document `url` addresses, retrieving it through the host.
    ///
    /// Retrieval is refused in a fixed order, most specific first: a URI the configuration never
    /// authorized, then one it authorized but did not pin, and only then a host with no way to
    /// retrieve anything. That order means a configuration mistake is always reported as itself,
    /// and the capability refusal is reached only by a request that was otherwise well-formed.
    fn load_remote_document(&mut self, url: &Url) -> Result<DocId, LoadFailure> {
        let source_id = url.as_str().to_owned();
        if let Some(id) = self.uri_to_id.get(&source_id) {
            return Ok(*id);
        }

        self.authorize_remote(url, &source_id)
            .map_err(LoadFailure::Retrieval)?;
        let Some(fetcher) = self.fetcher.get() else {
            return Err(LoadFailure::Retrieval(input_error(
                CODE_REMOTE_UNAVAILABLE,
                format!("this host cannot retrieve documents, and '{source_id}' is not local"),
                Some(&source_id),
                None,
            )));
        };

        self.reserve_document(&source_id)
            .map_err(LoadFailure::Retrieval)?;
        let raw = self
            .retrieve(fetcher, url, &source_id)
            .map_err(LoadFailure::Retrieval)?;
        // The policy caps the transfer, but the cap is the host's to enforce and the graph's
        // accounting is the core's; charging the bytes here keeps one document's size and the
        // graph total answerable by the same limits whichever way it arrived.
        let byte_len = u64::try_from(raw.len()).unwrap_or(u64::MAX);
        let next_total = self.admit_bytes(byte_len, &source_id)?;

        let observed = format!(
            "{INTEGRITY_PREFIX}{}",
            crate::emit::lower_hex(&Sha256::digest(&raw))
        );
        // Pinning is answered after retrieval so the compiler can hand back the digest it is
        // asking for. Nothing unpinned ever compiles either way; what the request buys is that
        // the only place to obtain the pin is the compiler itself, rather than the user hashing a
        // URL by hand. Authorization is unaffected — `allowHosts` already admitted this host.
        match self.config.remote.integrity.get(&source_id) {
            Some(pinned) if *pinned == observed => {}
            Some(pinned) => {
                return Err(LoadFailure::Retrieval(input_error(
                    CODE_REMOTE_INTEGRITY,
                    format!(
                        "'{source_id}' served bytes digesting to {observed}, but remote.integrity pins {pinned}; the document changed, or the response was not the one that was pinned"
                    ),
                    Some(&source_id),
                    None,
                )));
            }
            None => {
                return Err(LoadFailure::Retrieval(input_error(
                    CODE_REMOTE_UNPINNED,
                    format!(
                        "'{source_id}' is not pinned, and an unpinned document cannot be compiled reproducibly; record what it served by adding to remote.integrity: \"{source_id}\": \"{observed}\""
                    ),
                    Some(&source_id),
                    None,
                )));
            }
        }

        let id = self
            .admit(
                DocumentLocation::Remote(url.clone()),
                source_id.clone(),
                &raw,
                next_total,
            )
            .map_err(LoadFailure::Content)?;
        self.uri_to_id.insert(source_id, id);
        Ok(id)
    }

    /// Retrieves `url`, authorizing every hop the answer leads to before requesting it.
    ///
    /// The redirect budget and the allowlist are spent here rather than inside the host, so a
    /// redirect cannot reach a host the configuration never listed.
    fn retrieve(
        &self,
        fetcher: &dyn RemoteFetcher,
        url: &Url,
        source_id: &str,
    ) -> Result<Vec<u8>, Diagnostic> {
        let mut current = url.clone();
        // One request, plus one per redirect the budget allows.
        for _ in 0..=self.config.remote.max_redirects {
            self.authorize_remote(&current, source_id)?;
            let step = fetcher
                .fetch_once(current.as_str(), &self.policy)
                .map_err(|message| {
                    input_error(
                        CODE_REMOTE_RETRIEVAL,
                        format!(
                            "failed to retrieve '{}': {message}",
                            without_credentials(current.as_str())
                        ),
                        Some(source_id),
                        None,
                    )
                })?;
            match step {
                FetchStep::Body(bytes) => return Ok(bytes),
                FetchStep::Redirect(location) => {
                    let mut next = current.join(&location).map_err(|error| {
                        input_error(
                            CODE_REMOTE_RETRIEVAL,
                            format!(
                                "'{}' redirected to '{}', which is not a URI reference: {error}",
                                without_credentials(current.as_str()),
                                without_credentials(&location)
                            ),
                            Some(source_id),
                            None,
                        )
                    })?;
                    next.set_fragment(None);
                    current = next;
                }
            }
        }
        Err(input_error(
            CODE_REMOTE_RETRIEVAL,
            format!(
                "retrieving '{source_id}' took more than the {} redirects remote.maxRedirects allows",
                self.config.remote.max_redirects
            ),
            Some(source_id),
            None,
        ))
    }

    /// Refuses a URI the `remote` block does not authorize retrieving.
    fn authorize_remote(&self, url: &Url, source_id: &str) -> Result<(), Diagnostic> {
        let unauthorized = |reason: String| {
            Err(input_error(
                CODE_REMOTE_UNAUTHORIZED,
                format!(
                    "retrieving '{}' is not authorized: {reason}",
                    without_credentials(url.as_str())
                ),
                Some(source_id),
                None,
            ))
        };
        // Restated rather than inherited from the entry check: a redirect can name any scheme at
        // all, and it is authorized here rather than where the retrieval started.
        match url.scheme() {
            "https" => {}
            "http" if self.config.remote.allow_insecure => {}
            "http" => {
                return unauthorized(
                    "the scheme is http, and remote.allowInsecure is not set".to_owned(),
                );
            }
            scheme => return unauthorized(format!("'{scheme}' is not a retrievable scheme")),
        }
        // A retrieved document's URI is its identity, and identity is written into the generated
        // code. Refusing credentials here catches the redirect that config validation cannot see.
        if !url.username().is_empty() || url.password().is_some() {
            return unauthorized(
                "the URI carries credentials, which would be written into generated code"
                    .to_owned(),
            );
        }
        // Both remaining schemes are ones whose parser requires a host, and an empty host is
        // authorized by nothing: config resolution refuses an empty `allowHosts` entry.
        let host = url.host_str().unwrap_or_default();
        if !self.config.remote.authorizes_host(host) {
            return unauthorized(format!("'{host}' is not listed in remote.allowHosts"));
        }
        Ok(())
    }

    /// Refuses the document that would push the graph past `maxDocuments`.
    fn reserve_document(&self, source_id: &str) -> Result<(), Diagnostic> {
        let next_count = u64::try_from(self.documents.len())
            .unwrap_or(u64::MAX)
            .saturating_add(1);
        if next_count > self.config.limits.max_documents {
            return Err(limit_error(
                CODE_MAX_DOCUMENTS,
                "maxDocuments",
                self.config.limits.max_documents,
                source_id,
            ));
        }
        Ok(())
    }

    /// Charges `byte_len` against both size limits, returning the graph total it would produce.
    ///
    /// A document over `maxDocumentBytes` is too large on its own, while one that only takes the graph past `maxTotalBytes` is refused for what it would add, as a document past `maxDocuments` is.
    fn admit_bytes(&self, byte_len: u64, source_id: &str) -> Result<u64, LoadFailure> {
        if byte_len > self.config.limits.max_document_bytes {
            return Err(LoadFailure::Content(limit_error(
                CODE_MAX_DOCUMENT_BYTES,
                "maxDocumentBytes",
                self.config.limits.max_document_bytes,
                source_id,
            )));
        }
        let next_total = self.total_bytes.saturating_add(byte_len);
        if next_total > self.config.limits.max_total_bytes {
            return Err(LoadFailure::Retrieval(limit_error(
                CODE_MAX_TOTAL_BYTES,
                "maxTotalBytes",
                self.config.limits.max_total_bytes,
                source_id,
            )));
        }
        Ok(next_total)
    }

    /// Parses `raw` and seats it in the graph, whichever way it was obtained.
    fn admit(
        &mut self,
        location: DocumentLocation,
        source_id: String,
        raw: &[u8],
        next_total: u64,
    ) -> Result<DocId, Diagnostic> {
        let contains_anchor = declares_identifier(raw);
        let (mut value, warning) = parse_document(&location, raw, &source_id)?;
        if let Some(warning) = warning {
            self.warnings.push(warning);
        }
        // Every document is converted: a reference from another document into one names its 2.0 nodes, which the converted document's forward map moves onto its 3.0 tree.
        // A document refused here never joins the graph, so its bytes are the only place left to find the position of what refused it. Only a local document is given one, as only a local document is located after a compile.
        let local = matches!(location, DocumentLocation::File(_));
        let located = |mut diagnostic: Diagnostic| {
            if local {
                locate_in(raw, &source_id, std::slice::from_mut(&mut diagnostic));
            }
            diagnostic
        };
        let origin = self
            .convert_swagger2(&mut value, &source_id)
            .map_err(located)?;
        // The digest is of the bytes as written, whatever tree they were read as.
        let sha256 = Sha256::digest(raw).into();
        let (oas_version, self_uri) = self
            .seat(&value, &location, &source_id, contains_anchor, &origin)
            .map_err(|mut diagnostic| {
                origin.translate(&mut diagnostic);
                located(diagnostic)
            })?;
        let id = DocId(self.documents.len());
        self.documents.push(Rc::new(Document {
            id,
            location,
            source_id,
            value,
            sha256,
            byte_len: u64::try_from(raw.len()).unwrap_or(u64::MAX),
            oas_version,
            self_uri,
            origin,
        }));
        self.total_bytes = next_total;
        Ok(id)
    }

    /// Replaces a document's tree with the OpenAPI 3.0 tree it converts to when its root declares Swagger 2.0.
    fn convert_swagger2(
        &mut self,
        value: &mut Value,
        source_id: &str,
    ) -> Result<DocumentOrigin, Diagnostic> {
        let Some(root) = swagger2::detect(value, source_id)? else {
            return Ok(DocumentOrigin::OpenApi);
        };
        let conversion = swagger2::convert(root, source_id, None);
        let root = std::mem::replace(value, conversion.value);
        self.swagger2.push(Admitted {
            document: DocId(self.documents.len()),
            root,
            diagnostics: conversion.diagnostics,
            anchors: conversion.anchors,
            external: conversion.external,
        });
        Ok(DocumentOrigin::Swagger2(Box::new(Swagger2Origin {
            reverse: Arc::new(conversion.reverse),
            forward: conversion.forward,
        })))
    }

    /// Reads the line and `$self` of a document about to join the graph, and claims the identifiers it declares.
    fn seat(
        &mut self,
        value: &Value,
        location: &DocumentLocation,
        source_id: &str,
        contains_anchor: bool,
        origin: &DocumentOrigin,
    ) -> Result<(Option<OasVersion>, Option<Url>), Diagnostic> {
        let oas_version = self.declared_version(value, source_id, origin)?;
        let id = DocId(self.documents.len());
        let self_uri = self.declared_self(value, oas_version, location, source_id)?;
        let claims = ResourceClaims {
            pinned: &self.config.remote.integrity,
            own_uri: location.retrieved_from(),
            own_file: location.as_path(),
            source: &self.source,
            workspace_root: &self.workspace_root,
            allow_roots: &self.allow_roots,
            loaded_uris: &self.uri_to_id,
        };
        let identifiers = &mut self.identifiers;
        let claimed = (|| -> Result<(), Diagnostic> {
            if let Some(self_uri) = &self_uri {
                // Claimed before the schemas are scanned, so an `$id` repeating the document's own URI is the claim refused.
                claim_resource(
                    identifiers,
                    resource_base_uri(self_uri),
                    NodeLocation {
                        doc_id: id,
                        json_pointer: String::new(),
                    },
                    ResourceClaim {
                        keyword: "$self",
                        source_id,
                        pointer: "/$self",
                        claims,
                    },
                )?;
            }
            if contains_anchor {
                let base = self_uri.clone().unwrap_or_else(|| {
                    location
                        .retrieval_url()
                        .expect("a loaded document's location is representable as a retrieval URI")
                });
                let scan = AnchorScan {
                    doc_id: id,
                    source_id,
                    claims,
                    // The entry is admitted first, so a document admitted into an empty graph is the entry.
                    item_schema: reads_item_schema(
                        self.documents
                            .first()
                            .map_or(oas_version, |entry| entry.oas_version),
                    ),
                };
                collect_anchors(value, base, scan, identifiers)?;
            }
            Ok(())
        })();
        // Whether a file a claim names exists decides whether the claim stands, so its appearing or disappearing is a reason to compile again, whichever way this compile went.
        self.inputs
            .record_all(self.identifiers.named_files.iter().map(PathBuf::as_path));
        self.identifiers.named_files.clear();
        claimed?;
        Ok((oas_version, self_uri))
    }

    /// Reads the `$self` of a document about to be admitted, resolved against the URI it was retrieved from.
    ///
    /// Only an OpenAPI root declares one, and only one whose own `openapi` names 3.2 or later: the field is the document's identity, so a document on an earlier line keeps its retrieval URI even under a 3.2 entry. An entry whose line cannot be read declares nothing, because the parser stops the compile on that line.
    fn declared_self(
        &mut self,
        value: &Value,
        oas_version: Option<OasVersion>,
        location: &DocumentLocation,
        source_id: &str,
    ) -> Result<Option<Url>, Diagnostic> {
        let (Some(declared), Some(version)) = (value.get("$self"), oas_version) else {
            return Ok(None);
        };
        if version < OasVersion::V3_2 {
            self.warnings.push(self_requires_v3_2(source_id));
            return Ok(None);
        }
        let invalid = |message: String| {
            input_error(CODE_INVALID_SELF, message, Some(source_id), Some("/$self"))
        };
        let Some(text) = declared.as_str() else {
            return Err(invalid("$self must be a string URI reference".to_owned()));
        };
        let reference = fluent_uri::UriRef::parse(text)
            .map_err(|error| invalid(format!("$self '{text}' is not a URI reference: {error}")))?;
        // A base URI never carries a fragment (RFC 3986 §5.1), and the OpenAPI 3.2 schema refuses one in `$self`.
        if reference.has_fragment() {
            return Err(invalid(format!(
                "$self '{text}' carries a fragment, which a document's own URI may not"
            )));
        }
        location
            .retrieval_url()
            .expect("a loaded document's location is representable as a retrieval URI")
            .join(text)
            .map(Some)
            .map_err(|error| invalid(format!("$self '{text}' does not resolve to a URI: {error}")))
    }

    /// Reads the OpenAPI line of a document about to be admitted.
    ///
    /// The entry document is admitted first, so an empty graph means `value` is the entry, whose unsupported version the parser reports. Under a supported entry, any later OpenAPI document must declare a supported line too, and one declaring a different line is read under the entry's. Under an unsupported entry nothing is checked, so the entry's own error is the one the compile stops on. A root whose `openapi` member is a schema declares no line.
    /// A converted Swagger 2.0 document declares 3.0, and the warning names Swagger 2.0 for the side that declared it.
    fn declared_version(
        &mut self,
        value: &Value,
        source_id: &str,
        origin: &DocumentOrigin,
    ) -> Result<Option<OasVersion>, Diagnostic> {
        let Some(field) = value
            .get("openapi")
            .filter(|field| !is_schema_shaped(field))
        else {
            return Ok(None);
        };
        let declared = field.as_str().and_then(detect_version);
        let Some(entry) = self.documents.first() else {
            return Ok(declared);
        };
        let Some(entry_version) = entry.oas_version else {
            return Ok(declared);
        };
        let Some(declared) = declared else {
            return Err(unsupported_version(field, source_id));
        };
        if entry_version != declared {
            // Both sides converted would both declare 3.0, so at most one of them did.
            let converted = match (origin, &entry.origin) {
                (DocumentOrigin::Swagger2(_), _) => ConvertedSide::Document,
                (_, DocumentOrigin::Swagger2(_)) => ConvertedSide::Entry,
                // No fragment exists before the graph is loaded.
                (
                    DocumentOrigin::OpenApi | DocumentOrigin::Swagger2Fragment(_),
                    DocumentOrigin::OpenApi | DocumentOrigin::Swagger2Fragment(_),
                ) => ConvertedSide::Neither,
            };
            self.warnings.push(version_mismatch(
                source_id,
                declared,
                entry_version,
                converted,
            ));
        }
        Ok(Some(declared))
    }

    fn walk_node(
        &mut self,
        location: NodeLocation,
        context: WalkContext,
        base: Rc<Url>,
        ref_depth: u64,
        state: &mut TraversalState,
    ) -> Result<(), Diagnostic> {
        if context == WalkContext::Skip {
            return Ok(());
        }

        let document = self.documents.get(location.doc_id.0).cloned();
        let value = document
            .as_ref()
            .and_then(|document| {
                evaluate_pointer_trusted(&document.value, &location.json_pointer).ok()
            })
            .ok_or_else(|| {
                input_error(
                    CODE_POINTER,
                    format!("JSON Pointer '{}' does not resolve", location.json_pointer),
                    self.source_id(location.doc_id),
                    Some(&location.json_pointer),
                )
            })?;
        let doc_id = location.doc_id;
        let mut json_pointer = location.json_pointer;
        // `value` could only have been produced through the same `document.as_ref()` above.
        self.walk_resolved_node(
            ResolvedWalkNode {
                document: document.as_ref().expect("resolved document exists"),
                value,
                doc_id,
                context,
                base,
                ref_depth,
            },
            state,
            &mut json_pointer,
        )
    }

    fn walk_resolved_node(
        &mut self,
        node: ResolvedWalkNode<'_>,
        state: &mut TraversalState,
        json_pointer: &mut String,
    ) -> Result<(), Diagnostic> {
        enum Container<'value> {
            Object(&'value serde_json::Map<String, Value>),
            Array(&'value [Value]),
        }

        let ResolvedWalkNode {
            document,
            value,
            doc_id,
            context,
            base,
            ref_depth,
        } = node;
        let container = match value {
            Value::Object(object) => Container::Object(object),
            Value::Array(values) => Container::Array(values),
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => return Ok(()),
        };
        let location = WalkLocation {
            doc_id,
            json_pointer: Rc::from(json_pointer.as_str()),
        };
        let key = VisitKey {
            location: location.clone(),
            context,
            base: Rc::clone(&base),
        };
        if !self.visited.insert(key) {
            return Ok(());
        }

        state.stack.push(location.clone());
        let mut effective_base = base;
        if context == WalkContext::Schema
            && let Container::Object(object) = &container
            && let Some(id_value) = object.get("$id")
        {
            let Some(id) = id_value.as_str() else {
                return Err(input_error(
                    CODE_INVALID_REFERENCE,
                    "Schema Object $id must be a string URI reference",
                    self.source_id(doc_id),
                    Some(&append_pointer(json_pointer, "$id")),
                ));
            };
            effective_base = Rc::new(resolve_identity_uri(
                &effective_base,
                id,
                self.source_id(doc_id),
                Some(&append_pointer(json_pointer, "$id")),
            )?);
        }

        match container {
            Container::Object(object) => {
                if context.reads_references()
                    && let Some(reference_value) = object.get("$ref")
                {
                    let Some(reference) = reference_value.as_str() else {
                        return Err(input_error(
                            CODE_INVALID_REFERENCE,
                            "$ref must be a string URI reference",
                            self.source_id(doc_id),
                            Some(&append_pointer(json_pointer, "$ref")),
                        ));
                    };
                    self.follow_reference(
                        WalkPointer {
                            doc_id,
                            json_pointer,
                        },
                        context,
                        &effective_base,
                        reference,
                        ref_depth,
                        state,
                    )?;
                }
                if context == WalkContext::NonSchema
                    && let Some(Value::Array(requirements)) = object.get("security")
                    && self.reads_security_requirement_uris(doc_id, json_pointer)
                {
                    self.follow_security_requirement_uris(
                        WalkPointer {
                            doc_id,
                            json_pointer,
                        },
                        requirements,
                        &effective_base,
                        ref_depth,
                        state,
                    )?;
                }

                for (name, child) in object {
                    if context.reads_references() && matches!(name.as_str(), "$ref" | "$id") {
                        continue;
                    }
                    let child_context =
                        child_context(context, json_pointer, name, child, self.reads_item_schema());
                    if child_context == WalkContext::Skip {
                        continue;
                    }
                    let restore_length = json_pointer.len();
                    push_pointer_token(json_pointer, name);
                    let result = self.walk_resolved_node(
                        ResolvedWalkNode {
                            document,
                            value: child,
                            doc_id,
                            context: child_context,
                            base: Rc::clone(&effective_base),
                            ref_depth,
                        },
                        state,
                        json_pointer,
                    );
                    json_pointer.truncate(restore_length);
                    result?;
                }
            }
            Container::Array(values) => {
                let child_context = array_child_context(context);
                if child_context != WalkContext::Skip {
                    for (index, child) in values.iter().enumerate() {
                        let restore_length = json_pointer.len();
                        push_pointer_index(json_pointer, index);
                        let result = self.walk_resolved_node(
                            ResolvedWalkNode {
                                document,
                                value: child,
                                doc_id,
                                context: child_context,
                                base: Rc::clone(&effective_base),
                                ref_depth,
                            },
                            state,
                            json_pointer,
                        );
                        json_pointer.truncate(restore_length);
                        result?;
                    }
                }
            }
        }

        state.stack.pop();
        Ok(())
    }

    /// Follows the `$ref` of the node at `from`, walking its target in the context the reference was written in: a schema position reaches a schema, and an example position an Example Object.
    fn follow_reference(
        &mut self,
        from: WalkPointer<'_>,
        context: WalkContext,
        base: &Url,
        reference: &str,
        ref_depth: u64,
        state: &mut TraversalState,
    ) -> Result<(), Diagnostic> {
        let position = context.position();
        let reference_pointer = append_pointer(from.json_pointer, "$ref");
        let target_url = resolve_identity_uri(
            base,
            reference,
            self.source_id(from.doc_id),
            Some(&reference_pointer),
        )?;
        let target = if let Some(target) = registered_anchor_location(
            &target_url,
            &self.identifiers.anchors,
            self.source_id(from.doc_id),
            Some(&reference_pointer),
        )? {
            target
        } else if let Some(root) = registered_resource(&self.identifiers, &target_url) {
            // The URI names a schema resource already in the graph. Answer from the registry —
            // reaching for the filesystem here is what turns an `$id` into a fetch attempt.
            let within = pointer_from_url(
                &target_url,
                self.source_id(from.doc_id),
                Some(&reference_pointer),
            )?;
            NodeLocation {
                doc_id: root.doc_id,
                json_pointer: format!("{}{within}", root.json_pointer),
            }
        } else {
            let source_id = self.source_id(from.doc_id);
            let origin = self.documents[from.doc_id.0].location.origin();
            let target_id =
                match retrieval_from_url(&target_url, origin, source_id, Some(&reference_pointer))?
                {
                    Retrieval::File(target_path) => self.load_document(&target_path),
                    Retrieval::Remote(url) => self.load_remote_document(&url),
                }
                .map_err(|failure| match failure {
                    LoadFailure::Retrieval(diagnostic) => diagnostic
                        .with_source(self.documents[from.doc_id.0].source_id.as_str())
                        .with_json_pointer(&reference_pointer),
                    LoadFailure::Content(diagnostic) => diagnostic,
                })?;
            let target_document = &self.documents[target_id.0];
            let target = pointer_or_anchor(
                &rebased_on_self(target_document, &target_url),
                target_id,
                &self.identifiers.anchors,
                self.source_id(from.doc_id),
                Some(&reference_pointer),
            )?;
            target_document.forwarded(reference, &target_url, target)?
        };
        let target_document = Rc::clone(&self.documents[target.doc_id.0]);
        let context = self.target_context(from.doc_id, context, &target_document);
        let target_source = target_document.source_id.clone();
        let target_value =
            evaluate_pointer(&target_document.value, &target.json_pointer).map_err(|message| {
                input_error(
                    CODE_POINTER,
                    message,
                    Some(&target_source),
                    Some(&target.json_pointer),
                )
            })?;
        self.edges.push(ReferenceEdge {
            from: NodeLocation {
                doc_id: from.doc_id,
                json_pointer: from.json_pointer.to_owned(),
            },
            to: target.clone(),
            reference: reference.to_owned(),
            position,
        });

        let next_depth = ref_depth.saturating_add(1);
        if next_depth > self.config.limits.max_ref_depth {
            return Err(limit_error(
                CODE_MAX_REF_DEPTH,
                "maxRefDepth",
                self.config.limits.max_ref_depth,
                &target_source,
            ));
        }

        if state.stack.iter().any(|ancestor| {
            ancestor.doc_id == target.doc_id
                && ancestor.json_pointer.as_ref() == target.json_pointer
        }) {
            let start = state
                .active_references
                .iter()
                .position(|active| active.target == target)
                .unwrap_or(usize::MAX)
                .checked_add(1)
                .unwrap_or(0);
            let active_non_schema = state.active_references[start..]
                .iter()
                .any(|active| active.position == PositionKind::NonSchema);
            if active_non_schema || position == PositionKind::NonSchema {
                return Err(input_error(
                    CODE_NON_SCHEMA_CYCLE,
                    "reference cycle passes through a non-schema OpenAPI position",
                    Some(&target_source),
                    Some(&target.json_pointer),
                ));
            }
            return Ok(());
        }

        let target_base = Rc::new(self.base_at_target(&target, position)?);
        state.active_references.push(ActiveReference {
            target: target.clone(),
            position,
        });
        let target_doc_id = target.doc_id;
        let mut target_pointer = target.json_pointer;
        // A Reference Object stands where the object it names would, so the target is walked as that object: a referenced Callback Object is still a map.
        let result = self.walk_resolved_node(
            ResolvedWalkNode {
                document: &target_document,
                value: target_value,
                doc_id: target_doc_id,
                context,
                base: target_base,
                ref_depth: next_depth,
            },
            state,
            &mut target_pointer,
        );
        state.active_references.pop();
        result
    }

    /// The context the target of a `$ref` written in `context` in the document `referring` is walked in.
    ///
    /// A Swagger 2.0 document reads a parameter or a response from a document that declares neither `swagger` nor `openapi` by Swagger 2.0 rules, and so does a chain of references through such documents; a chain into any other document reads that document by its own rules.
    fn target_context(
        &self,
        referring: DocId,
        context: WalkContext,
        target: &Document,
    ) -> WalkContext {
        let swagger2 = match context {
            WalkContext::NonSchema => {
                matches!(
                    self.documents[referring.0].origin,
                    DocumentOrigin::Swagger2(_)
                )
            }
            WalkContext::Swagger2Object => true,
            context => return context,
        };
        if swagger2
            && target.oas_version.is_none()
            && matches!(target.origin, DocumentOrigin::OpenApi)
            && self
                .documents
                .first()
                .is_some_and(|entry| entry.id != target.id)
        {
            WalkContext::Swagger2Object
        } else {
            WalkContext::NonSchema
        }
    }

    /// Whether the object at `json_pointer` holds security requirements whose keys OpenAPI 3.2 may write as URI references: the entry document's root, or an operation.
    ///
    /// The position is read from the pointer alone, because a path item reached through a `$ref` can sit anywhere in its document, under an extension included.
    fn reads_security_requirement_uris(&self, doc_id: DocId, json_pointer: &str) -> bool {
        let mut reversed = json_pointer.rsplit('/');
        let last = reversed.next();
        let parent = reversed.next();
        self.documents.first().is_some_and(|entry| {
            entry.oas_version >= Some(OasVersion::V3_2)
                && ((json_pointer.is_empty() && doc_id == entry.id)
                    || last
                        .is_some_and(|last| FIXED_METHODS.contains(&last) || last == QUERY_METHOD)
                    || parent == Some("additionalOperations"))
        })
    }

    /// Loads the Security Scheme Objects that the keys of `requirements` name as URI references, so the parser can resolve them.
    ///
    /// A key equal to an entry-document component name is that component, so it is never read as a reference, and neither is a bare name (see [`looks_like_uri_reference`]), so a misspelled component name is never retrieved as a document beside this one.
    /// A key that names nothing loadable is left alone: a local document that does not exist, a fragment that does not resolve, or a target that is not a Security Scheme Object stays an undeclared scheme for the client model to report.
    /// A document that does exist is retrieved exactly as a `$ref` to it would be, under the same authorization, pinning and limits, and fails the same way.
    fn follow_security_requirement_uris(
        &mut self,
        from: WalkPointer<'_>,
        requirements: &[Value],
        base: &Url,
        ref_depth: u64,
        state: &mut TraversalState,
    ) -> Result<(), Diagnostic> {
        let security_pointer = append_pointer(from.json_pointer, "security");
        // A requirement that is not an object holds no keys; the parser reports its shape.
        let requirements = requirements
            .iter()
            .enumerate()
            .filter_map(|(index, requirement)| Some((index, requirement.as_object()?)));
        for (index, requirement) in requirements {
            for key in requirement.keys() {
                if !looks_like_uri_reference(key) || self.names_entry_security_scheme(key) {
                    continue;
                }
                let key_pointer =
                    append_pointer(&append_pointer_index(&security_pointer, index), key);
                self.follow_security_requirement_uri(
                    from.doc_id,
                    &key_pointer,
                    base,
                    key,
                    ref_depth,
                    state,
                )?;
            }
        }
        Ok(())
    }

    fn names_entry_security_scheme(&self, key: &str) -> bool {
        self.documents
            .first()
            .and_then(|entry| entry.value.get("components"))
            .and_then(|components| components.get("securitySchemes"))
            .and_then(Value::as_object)
            .is_some_and(|schemes| schemes.contains_key(key))
    }

    fn follow_security_requirement_uri(
        &mut self,
        doc_id: DocId,
        key_pointer: &str,
        base: &Url,
        key: &str,
        ref_depth: u64,
        state: &mut TraversalState,
    ) -> Result<(), Diagnostic> {
        let Ok(target_url) = base.join(key) else {
            return Ok(());
        };
        match self.read_security_requirement_target(doc_id, key_pointer, &target_url)? {
            SecurityKeyTarget::Read(target_id) => {
                self.walk_security_scheme(target_id, &target_url, ref_depth, state)
            }
            SecurityKeyTarget::Schema => Ok(()),
            SecurityKeyTarget::Unread => {
                self.pending_security_keys.push(PendingSecurityKey {
                    target_url,
                    ref_depth,
                });
                Ok(())
            }
        }
    }

    /// Follows each pending security requirement key that now names a document by its `$self`, until a pass follows none.
    ///
    /// The parser resolves keys once every document is read, so a key written before the document it names by `$self` is reached still reaches that document's scheme, and whatever that scheme references has to be loaded too.
    fn follow_pending_security_keys(&mut self) -> Result<(), Diagnostic> {
        loop {
            let mut named = Vec::new();
            for key in std::mem::take(&mut self.pending_security_keys) {
                match self.self_named_document(&key.target_url) {
                    Some(target_id) => named.push((target_id, key)),
                    None => self.pending_security_keys.push(key),
                }
            }
            if named.is_empty() {
                return Ok(());
            }
            for (target_id, key) in named {
                self.walk_security_scheme(
                    target_id,
                    &key.target_url,
                    key.ref_depth,
                    &mut TraversalState::default(),
                )?;
            }
        }
    }

    /// The document that names itself `url` by its `$self`, if one has been read.
    fn self_named_document(&self, url: &Url) -> Option<DocId> {
        registered_resource(&self.identifiers, url)
            .filter(|resource| {
                resource.json_pointer.is_empty()
                    && self.documents[resource.doc_id.0].self_uri.is_some()
            })
            .map(|resource| resource.doc_id)
    }

    /// Walks the Security Scheme Object a requirement key at `target_url` reaches in `target_id`, as a `$ref` written at the key would.
    fn walk_security_scheme(
        &mut self,
        target_id: DocId,
        target_url: &Url,
        ref_depth: u64,
        state: &mut TraversalState,
    ) -> Result<(), Diagnostic> {
        let Ok(json_pointer) = pointer_from_url(target_url, None, None) else {
            return Ok(());
        };
        let target_document = &self.documents[target_id.0];
        let names_scheme =
            evaluate_pointer(&target_document.value, &json_pointer).is_ok_and(|value| {
                may_name_security_scheme(
                    &json_pointer,
                    value,
                    target_document.oas_version.is_some(),
                )
            });
        if !names_scheme {
            return Ok(());
        }
        // The key is followed like a `$ref` written at its position, so it counts toward the same depth limit.
        let next_depth = ref_depth.saturating_add(1);
        if next_depth > self.config.limits.max_ref_depth {
            return Err(limit_error(
                CODE_MAX_REF_DEPTH,
                "maxRefDepth",
                self.config.limits.max_ref_depth,
                &target_document.source_id,
            ));
        }
        let target = NodeLocation {
            doc_id: target_id,
            json_pointer,
        };
        let target_base = Rc::new(self.base_at_target(&target, PositionKind::NonSchema)?);
        self.walk_node(
            target,
            WalkContext::NonSchema,
            target_base,
            next_depth,
            state,
        )
    }

    /// The document a URI-shaped security requirement key names, read the way a `$ref` to it would be.
    fn read_security_requirement_target(
        &mut self,
        doc_id: DocId,
        key_pointer: &str,
        target_url: &Url,
    ) -> Result<SecurityKeyTarget, Diagnostic> {
        // A document already read can be named by its `$self`, and the scheme the key reaches in it still has to be walked.
        if let Some(target_id) = self.self_named_document(target_url) {
            return Ok(SecurityKeyTarget::Read(target_id));
        }
        // A schema resource or anchor is never a Security Scheme Object, and is already in the graph.
        if registered_resource(&self.identifiers, target_url).is_some()
            || !matches!(
                registered_anchor_location(target_url, &self.identifiers.anchors, None, None),
                Ok(None)
            )
        {
            return Ok(SecurityKeyTarget::Schema);
        }
        let origin = self.documents[doc_id.0].location.origin();
        let Ok(retrieval) = retrieval_from_url(target_url, origin, None, None) else {
            return Ok(SecurityKeyTarget::Unread);
        };
        let loaded = match retrieval {
            Retrieval::File(path) => {
                if self.source.canonicalize(&path).is_err() {
                    // The document named here does not exist yet, and its appearance is what would make the key resolve.
                    self.inputs.record(&path);
                    return Ok(SecurityKeyTarget::Unread);
                }
                self.load_document(&path)
            }
            Retrieval::Remote(url) => self.load_remote_document(&url),
        };
        loaded
            .map(SecurityKeyTarget::Read)
            .map_err(|failure| match failure {
                LoadFailure::Retrieval(diagnostic) => diagnostic
                    .with_source(self.documents[doc_id.0].source_id.as_str())
                    .with_json_pointer(key_pointer),
                LoadFailure::Content(diagnostic) => diagnostic,
            })
    }

    fn base_at_target(
        &self,
        target: &NodeLocation,
        expected_position: PositionKind,
    ) -> Result<Url, Diagnostic> {
        base_at_document(
            &self.documents[target.doc_id.0],
            &target.json_pointer,
            expected_position,
            self.reads_item_schema(),
        )
    }

    fn reads_item_schema(&self) -> bool {
        reads_item_schema(self.documents.first().and_then(|entry| entry.oas_version))
    }

    fn source_id(&self, id: DocId) -> Option<&str> {
        self.documents
            .get(id.0)
            .map(|document| document.source_id.as_str())
    }
}

/// Computes the base URI in force at one node, walking the `$id` chain down to it.
///
/// Shared by the graph builder (which needs it while walking references) and the finished graph
/// (which needs it to resolve the dynamic-reference keywords), so it takes the document slice
/// rather than either owner.
fn base_at(
    documents: &[Document],
    doc_id: DocId,
    json_pointer: &str,
    expected_position: PositionKind,
) -> Result<Url, Diagnostic> {
    let document = &documents[doc_id.0];
    base_at_document(
        document,
        json_pointer,
        expected_position,
        reads_item_schema(documents.first().and_then(|entry| entry.oas_version)),
    )
}

fn base_at_document(
    document: &Document,
    json_pointer: &str,
    expected_position: PositionKind,
    item_schema: bool,
) -> Result<Url, Diagnostic> {
    let mut base = document.base_uri().map_err(|message| {
        input_error(
            CODE_INVALID_REFERENCE,
            message,
            Some(&document.source_id),
            Some(json_pointer),
        )
    })?;
    if json_pointer.is_empty() {
        return Ok(base);
    }

    let mut value = &document.value;
    let mut pointer = String::new();
    let mut context = if is_openapi_root(document.id, &document.value) {
        WalkContext::NonSchema
    } else {
        match expected_position {
            PositionKind::Schema => WalkContext::Schema,
            PositionKind::NonSchema => WalkContext::NonSchema,
        }
    };
    for encoded_token in json_pointer[1..].split('/') {
        if context == WalkContext::Schema
            && let Value::Object(object) = value
            && let Some(id_value) = object.get("$id")
        {
            let Some(id) = id_value.as_str() else {
                return Err(input_error(
                    CODE_INVALID_REFERENCE,
                    "Schema Object $id must be a string URI reference",
                    Some(&document.source_id),
                    Some(&append_pointer(&pointer, "$id")),
                ));
            };
            let id_pointer = append_pointer(&pointer, "$id");
            base = resolve_identity_uri(&base, id, Some(&document.source_id), Some(&id_pointer))?;
        }

        let token = unescape_pointer_token_borrowed(encoded_token).map_err(|message| {
            input_error(
                CODE_INVALID_REFERENCE,
                message,
                Some(&document.source_id),
                Some(json_pointer),
            )
        })?;
        let pointer_error = || {
            input_error(
                CODE_POINTER,
                format!("JSON Pointer '{json_pointer}' does not resolve"),
                Some(&document.source_id),
                Some(json_pointer),
            )
        };
        let (child, next_context) = match value {
            Value::Object(object) => {
                let child = object.get(token.as_ref()).ok_or_else(pointer_error)?;
                (
                    child,
                    child_context(context, &pointer, token.as_ref(), child, item_schema),
                )
            }
            Value::Array(array) => {
                let child = token
                    .parse::<usize>()
                    .ok()
                    .and_then(|index| array.get(index))
                    .ok_or_else(pointer_error)?;
                let next_context = array_child_context(context);
                (child, next_context)
            }
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {
                return Err(pointer_error());
            }
        };
        context = next_context;
        pointer = append_pointer(&pointer, token.as_ref());
        value = child;
    }
    Ok(base)
}

/// The schema resource a URI names, if the graph holds one.
///
/// `resource_base_uri` copies the URI to strip its fragment, so the empty-registry check comes
/// first: a document declaring no `$id` can never match, and every reference resolution passes
/// through here.
fn registered_resource<'a>(
    identifiers: &'a IdentifierRegistry,
    url: &Url,
) -> Option<&'a NodeLocation> {
    if identifiers.resources.is_empty() {
        return None;
    }
    identifiers.resources.get(&resource_base_uri(url))
}

fn missing_document_error(id: DocId) -> Diagnostic {
    input_error(
        CODE_INVALID_REFERENCE,
        format!("document ID {} is not present in this graph", id.index()),
        None,
        None,
    )
}

/// Registers the two dynamic identifier keywords carried by one schema object.
///
/// `$dynamicAnchor` lands in two maps on purpose. §8.2.2 makes it create an ordinary plain-name
/// fragment, so `$ref: "#name"` must find it exactly as it would an `$anchor`; and it lands in the
/// dynamic map because the reverse does *not* hold — a plain `$anchor` is never eligible for
/// dynamic-scope resolution, an asymmetry the 2020-12 test suite pins explicitly.
fn collect_dynamic_identifiers(
    object: &serde_json::Map<String, Value>,
    doc_id: DocId,
    pointer: &str,
    base: &Url,
    source_id: &str,
    identifiers: &mut IdentifierRegistry,
) -> Result<(), Diagnostic> {
    let resource = resource_base_uri(base);
    if let Some(anchor_value) = object.get("$dynamicAnchor") {
        let anchor_pointer = append_pointer(pointer, "$dynamicAnchor");
        let Some(name) = anchor_value.as_str() else {
            return Err(input_error(
                CODE_INVALID_REFERENCE,
                "Schema Object $dynamicAnchor must be a valid plain name",
                Some(source_id),
                Some(&anchor_pointer),
            ));
        };
        if !valid_anchor_name(name) {
            return Err(input_error(
                CODE_INVALID_REFERENCE,
                format!("Schema Object $dynamicAnchor '{name}' is not a valid plain name"),
                Some(source_id),
                Some(&anchor_pointer),
            ));
        }
        let location = NodeLocation {
            doc_id,
            json_pointer: pointer.to_owned(),
        };
        let plain_key = (resource.clone(), name.to_owned());
        // §8.2.2: "The effect of specifying the same fragment name multiple times within the same
        // resource, using any combination of $anchor and/or $dynamicAnchor, is undefined.
        // Implementations MAY raise an error if such usage is detected." Raise it — the same call
        // the plain `$anchor` path already makes.
        if identifiers.anchors.contains_key(&plain_key) {
            return Err(input_error(
                CODE_INVALID_REFERENCE,
                format!("duplicate $dynamicAnchor '{name}' in the same schema resource"),
                Some(source_id),
                Some(&anchor_pointer),
            ));
        }
        identifiers.anchors.insert(plain_key, location.clone());
        identifiers
            .dynamic_anchors
            .insert((name.to_owned(), resource.clone()), location);
    }
    if let Some(anchor_value) = object.get("$recursiveAnchor") {
        let anchor_pointer = append_pointer(pointer, "$recursiveAnchor");
        let Some(enabled) = anchor_value.as_bool() else {
            return Err(input_error(
                CODE_INVALID_REFERENCE,
                "Schema Object $recursiveAnchor must be a boolean",
                Some(source_id),
                Some(&anchor_pointer),
            ));
        };
        // "Omitting this keyword has the same behavior as a value of false" — so a `false` records
        // nothing. The walk is pre-order, so the first hit in a resource is its outermost one.
        if enabled {
            identifiers
                .recursive_anchors
                .entry(resource)
                .or_insert(NodeLocation {
                    doc_id,
                    json_pointer: pointer.to_owned(),
                });
        }
    }
    Ok(())
}

/// Whether `value`, the root of document `doc_id`, is an OpenAPI Object rather than a schema.
///
/// A referenced root whose `openapi` member is a schema — an object or a boolean, as in a schema map with an entry of that name — is a schema resource. Any other `openapi` value, a number included, can only be an OpenAPI version, read or refused as one. The entry is meant to be an OpenAPI document whatever it declares, so the parser reports a value it cannot read.
fn is_openapi_root(doc_id: DocId, value: &Value) -> bool {
    match value.get("openapi") {
        Some(field) if is_schema_shaped(field) => doc_id == DocId::ENTRY,
        Some(_) => true,
        None => false,
    }
}

/// Whether `value` could be a JSON Schema, which is always an object or a boolean.
const fn is_schema_shaped(value: &Value) -> bool {
    matches!(value, Value::Object(_) | Value::Bool(_))
}

fn collect_anchors(
    value: &Value,
    base: Url,
    scan: AnchorScan<'_>,
    identifiers: &mut IdentifierRegistry,
) -> Result<(), Diagnostic> {
    let context = if is_openapi_root(scan.doc_id, value) {
        WalkContext::NonSchema
    } else {
        WalkContext::Schema
    };
    collect_anchors_at(value, "", context, base, scan, identifiers)
}

fn collect_anchors_at(
    value: &Value,
    pointer: &str,
    context: WalkContext,
    mut base: Url,
    scan: AnchorScan<'_>,
    identifiers: &mut IdentifierRegistry,
) -> Result<(), Diagnostic> {
    if context == WalkContext::Skip {
        return Ok(());
    }

    if context == WalkContext::Schema
        && let Value::Object(object) = value
        && let Some(id_value) = object.get("$id")
    {
        let Some(id) = id_value.as_str() else {
            return Ok(());
        };
        let Ok(resolved) = resolve_identity_uri(
            &base,
            id,
            Some(scan.source_id),
            Some(&append_pointer(pointer, "$id")),
        ) else {
            return Ok(());
        };
        base = resolved;
        // `$id` is what makes this subtree a schema *resource*, and resource identity is the unit
        // the dynamic-scope walk counts in. Record the root so a dynamic reference resolving to
        // this resource's URI can find the schema it names.
        claim_resource(
            identifiers,
            resource_base_uri(&base),
            NodeLocation {
                doc_id: scan.doc_id,
                json_pointer: pointer.to_owned(),
            },
            ResourceClaim {
                keyword: "$id",
                source_id: scan.source_id,
                pointer: &append_pointer(pointer, "$id"),
                claims: scan.claims,
            },
        )?;
    }

    if context == WalkContext::Schema
        && let Value::Object(object) = value
    {
        collect_dynamic_identifiers(
            object,
            scan.doc_id,
            pointer,
            &base,
            scan.source_id,
            identifiers,
        )?;
    }

    if context == WalkContext::Schema
        && let Value::Object(object) = value
        && let Some(anchor_value) = object.get("$anchor")
    {
        let anchor_pointer = append_pointer(pointer, "$anchor");
        let Some(name) = anchor_value.as_str() else {
            return Err(input_error(
                CODE_INVALID_REFERENCE,
                "Schema Object $anchor must be a valid plain name",
                Some(scan.source_id),
                Some(&anchor_pointer),
            ));
        };
        if !valid_anchor_name(name) {
            return Err(input_error(
                CODE_INVALID_REFERENCE,
                format!("Schema Object $anchor '{name}' is not a valid plain name"),
                Some(scan.source_id),
                Some(&anchor_pointer),
            ));
        }
        let key = (resource_base_uri(&base), name.to_owned());
        if identifiers.anchors.contains_key(&key) {
            return Err(input_error(
                CODE_INVALID_REFERENCE,
                format!("duplicate $anchor '{name}' in the same schema resource"),
                Some(scan.source_id),
                Some(&anchor_pointer),
            ));
        }
        identifiers.anchors.insert(
            key,
            NodeLocation {
                doc_id: scan.doc_id,
                json_pointer: pointer.to_owned(),
            },
        );
    }

    match value {
        Value::Object(object) => {
            for (name, child) in object {
                let child_context = child_context(context, pointer, name, child, scan.item_schema);
                if child_context != WalkContext::Skip {
                    collect_anchors_at(
                        child,
                        &append_pointer(pointer, name),
                        child_context,
                        base.clone(),
                        scan,
                        identifiers,
                    )?;
                }
            }
        }
        Value::Array(array) => {
            let child_context = array_child_context(context);
            if child_context != WalkContext::Skip {
                for (index, child) in array.iter().enumerate() {
                    collect_anchors_at(
                        child,
                        &append_pointer_index(pointer, index),
                        child_context,
                        base.clone(),
                        scan,
                        identifiers,
                    )?;
                }
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
    Ok(())
}

/// Where one identity claim was written, and what the document making it may claim.
struct ResourceClaim<'a> {
    /// The keyword making the claim: `$id` for a schema resource, `$self` for a whole document.
    keyword: &'static str,
    source_id: &'a str,
    /// The pointer to the keyword, which is where a refused claim is reported.
    pointer: &'a str,
    claims: ResourceClaims<'a>,
}

/// Records `resource` as the URI naming `location`, so a reference to it is answered from the registry.
fn claim_resource(
    identifiers: &mut IdentifierRegistry,
    resource: String,
    location: NodeLocation,
    claim: ResourceClaim<'_>,
) -> Result<(), Diagnostic> {
    let ResourceClaim {
        keyword,
        source_id,
        pointer,
        claims,
    } = claim;
    // The configuration says that URI has particular bytes; the document says it *is* that URI.
    // Resolving that in the document's favour is what would let any document in the graph stand in for a pinned one, unrequested and unhashed, so it is refused instead.
    if claims.pinned.contains_key(&resource) && claims.own_uri != Some(resource.as_str()) {
        return Err(input_error(
            CODE_ID_CLAIMS_PINNED,
            format!(
                "{keyword} claims '{resource}', which remote.integrity pins; a document may only claim the URI it was retrieved from"
            ),
            Some(source_id),
            Some(pointer),
        ));
    }
    // A document that arrived over the network does not get to choose which local files are read, and naming itself as one would replace that file for every reference to it, read or not.
    if claims.own_uri.is_some() && resource.starts_with("file:") {
        return Err(input_error(
            CODE_LOCAL_FROM_RETRIEVED,
            format!(
                "{keyword} claims the local file '{resource}', which a document retrieved over the network may not"
            ),
            Some(source_id),
            Some(pointer),
        ));
    }
    // Another document at that URI is the resource it names, and its own references resolve against it.
    // A claim answered from the registry instead would hand every reference to it, its own fragment references included, to the claimant.
    // A local file is that document whether or not it has been read yet, so the outcome cannot depend on which of the two was reached first; it is compared by canonical path, the way the loader keys what it reads, so a symlink or a query spells the same file.
    // A file outside every authorized root can never be read, so naming one takes nothing from it, and a directory or a pipe is no document at all.
    let url = Url::parse(&resource).ok();
    let names_another_document = match url
        .as_ref()
        .filter(|url| url.scheme() == "file")
        .and_then(file_path_from_url)
    {
        Some(path) => {
            let canonical = claims.source.canonicalize(&path);
            identifiers.named_files.push(path);
            canonical.is_ok_and(|canonical| {
                claims.own_file != Some(canonical.as_path())
                    && authorize_path(&canonical, claims.workspace_root, claims.allow_roots).is_ok()
                    && claims.source.is_document(&canonical)
            })
        }
        None => url.is_some_and(|url| claims.loaded_uris.contains_key(url.as_str())),
    };
    if names_another_document {
        return Err(input_error(
            CODE_DUPLICATE_RESOURCE,
            format!(
                "{keyword} '{resource}' names the location of another document; one URI names one resource"
            ),
            Some(source_id),
            Some(pointer),
        ));
    }
    // A second claim on one URI is refused rather than dropped: whichever arrived first would silently answer every reference to it, and which one that is depends on load order.
    match identifiers.resources.entry(resource) {
        std::collections::btree_map::Entry::Vacant(slot) => {
            slot.insert(location);
            Ok(())
        }
        std::collections::btree_map::Entry::Occupied(taken) => Err(input_error(
            CODE_DUPLICATE_RESOURCE,
            format!(
                "{keyword} '{}' is already declared as a resource; one URI names one resource",
                taken.key()
            ),
            Some(source_id),
            Some(pointer),
        )),
    }
}

fn valid_anchor_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn resource_base_uri(url: &Url) -> String {
    let mut resource = url.clone();
    resource.set_fragment(None);
    resource.into()
}

pub(crate) fn document_byte_len(
    source: &dyn DocumentSource,
    path: &Path,
    source_id: &str,
) -> Result<u64, Diagnostic> {
    source.byte_len(path).map_err(|error| {
        io_error(
            CODE_DOCUMENT_IO,
            format!("failed to read document metadata for '{source_id}': {error}"),
            Some(source_id),
            None,
        )
    })
}

type DocumentParser = fn(&[u8], &str) -> Result<Value, Diagnostic>;

fn parse_document(
    location: &DocumentLocation,
    raw: &[u8],
    source_id: &str,
) -> Result<(Value, Option<Diagnostic>), Diagnostic> {
    match location.extension() {
        // The extension names the primary parser; the other is the fallback. The warning reports the
        // format actually used, and `combined_parse_error` always receives the errors in canonical
        // (json, yaml) order with the primary parser's position.
        Some(ext @ ("json" | "yaml" | "yml")) => {
            let (primary, fallback, fell_back_to) = if ext == "json" {
                (
                    parse_json as DocumentParser,
                    parse_yaml as DocumentParser,
                    "YAML",
                )
            } else {
                (
                    parse_yaml as DocumentParser,
                    parse_json as DocumentParser,
                    "JSON",
                )
            };
            match parse_with_fallback(raw, source_id, primary, fallback) {
                Ok((value, false)) => Ok((value, None)),
                Ok((value, true)) => Ok((
                    value,
                    Some(extension_fallback_warning(
                        source_id,
                        &format!(".{ext}"),
                        fell_back_to,
                    )),
                )),
                Err(errors) => {
                    let (primary_error, fallback_error) = *errors;
                    let (line, col) = (primary_error.line, primary_error.col);
                    let (json_error, yaml_error) = if ext == "json" {
                        (primary_error, fallback_error)
                    } else {
                        (fallback_error, primary_error)
                    };
                    Err(combined_parse_error(
                        source_id, line, col, json_error, yaml_error,
                    ))
                }
            }
        }
        _ => match parse_with_fallback(raw, source_id, parse_json, parse_yaml) {
            Ok((value, _)) => Ok((value, None)),
            Err(errors) => {
                let (json_error, yaml_error) = *errors;
                Err(combined_parse_error(
                    source_id, None, None, json_error, yaml_error,
                ))
            }
        },
    }
}

fn parse_with_fallback(
    raw: &[u8],
    source_id: &str,
    primary: DocumentParser,
    fallback: DocumentParser,
) -> Result<(Value, bool), Box<(Diagnostic, Diagnostic)>> {
    match primary(raw, source_id) {
        Ok(value) => Ok((value, false)),
        Err(primary_error) => match fallback(raw, source_id) {
            Ok(value) => Ok((value, true)),
            Err(fallback_error) => Err(Box::new((primary_error, fallback_error))),
        },
    }
}

fn combined_parse_error(
    source_id: &str,
    line: Option<u32>,
    col: Option<u32>,
    json_error: Diagnostic,
    yaml_error: Diagnostic,
) -> Diagnostic {
    let mut diagnostic = input_error(
        CODE_DOCUMENT_PARSE,
        format!(
            "document is neither valid JSON nor YAML: {}; {}",
            json_error.message, yaml_error.message
        ),
        Some(source_id),
        None,
    );
    diagnostic.line = line;
    diagnostic.col = col;
    diagnostic
}

fn extension_fallback_warning(source_id: &str, extension: &str, format: &str) -> Diagnostic {
    let mut diagnostic = Diagnostic::input(
        CODE_EXTENSION_FALLBACK,
        format!("document '{source_id}' has extension '{extension}' but parsed as {format}"),
    )
    .with_source(source_id);
    diagnostic.severity = Severity::Warning;
    diagnostic
}

/// Classifies the configured entry, which config resolution left as either an absolute path or the
/// literal URI text of `input.url`.
fn configured_entry_location(path: &Path) -> Result<Retrieval, Diagnostic> {
    if is_rooted(path) {
        return Ok(Retrieval::File(path.to_path_buf()));
    }
    let Some(value) = path.to_str() else {
        return Ok(Retrieval::File(path.to_path_buf()));
    };
    let Ok(url) = Url::parse(value) else {
        return Ok(Retrieval::File(path.to_path_buf()));
    };
    // The entry is what the person running the compiler named, so nothing narrows it.
    retrieval_from_url(&url, Origin::Local, None, None)
}

/// Fast-reject that gates the identifier tree walk over the *raw* file bytes. It must also
/// fire on spellings that escape the `$`: a document can write the key with the dollar as a
/// JSON or YAML unicode/hex character escape and still parse to the key `$anchor`. Missing
/// one skips registration silently — later refs fail to resolve and duplicate-anchor
/// validation never runs. Over-triggering is harmless (the walk just finds no identifier
/// keys); a false negative is not, so the pairs below need no false negatives, not exactness.
///
/// `$id` earns its place despite matching plenty of unrelated text: it is what creates a
/// schema resource, and resource registration must not depend on whether the document also
/// happens to declare an anchor — that would make `$id` mean different things in two
/// documents differing only in an unrelated keyword.
///
/// Every spelling starts with `$` or `\`, so one SIMD `memchr2` pass finds every candidate
/// position; the per-candidate work is then a handful of `starts_with` checks. Scanning the
/// three spellings independently with `windows()` walked the whole file three times over and
/// cost ~4.5 ns/byte — 50 ms of the 216 ms GitHub compile, for a document that declares no
/// identifier at all.
fn declares_identifier(raw: &[u8]) -> bool {
    // The dollar as the unicode escape U+0024 (JSON, and YAML double-quoted) — the literal
    // bytes `\`, `u`, `0`, `0`, `2`, `4`.
    const ESCAPED_UNICODE_DOLLAR: &[u8] = &[0x5C, 0x75, 0x30, 0x30, 0x32, 0x34];
    // The dollar as the YAML hex escape \x24.
    const ESCAPED_HEX_DOLLAR: &[u8] = br"\x24";
    const IDENTIFIER_SUFFIXES: [&[u8]; 4] =
        [b"anchor", b"dynamicAnchor", b"recursiveAnchor", b"id"];

    memchr::memchr2_iter(b'$', b'\\', raw).any(|index| {
        let candidate = &raw[index..];
        let suffix = if candidate[0] == b'$' {
            &candidate[1..]
        } else if candidate.starts_with(ESCAPED_UNICODE_DOLLAR) {
            &candidate[ESCAPED_UNICODE_DOLLAR.len()..]
        } else if candidate.starts_with(ESCAPED_HEX_DOLLAR) {
            &candidate[ESCAPED_HEX_DOLLAR.len()..]
        } else {
            return false;
        };
        IDENTIFIER_SUFFIXES
            .iter()
            .any(|identifier| suffix.starts_with(identifier))
    })
}

/// Parses a JSON document into an owned `Value`, rejecting duplicate object keys.
///
/// This is the single largest item left in `load_graph` — 18.2 ms of GitHub's 11.3 MB spec —
/// so "swap in a SIMD parser" comes up. It was benchmarked properly on the real corpora and the
/// answer is no. Tokenizing is not the cost: deserializing to `serde::de::IgnoredAny`, which
/// tokenizes and validates but builds nothing, is 5.6 ms — **30% of the work. The other 70% is
/// materializing the tree**: a `String` per key, a `String` per string value, an `IndexMap` per
/// object, across GitHub's 69,973 objects and 192,169 keys. A SIMD front end feeding the same
/// tree therefore buys nothing, and measurement agrees exactly: simd-json into
/// `serde_json::Value` is 18.2 ms, indistinguishable from this.
///
/// The parsers that are genuinely faster are faster because they build a *different* tree, and
/// each one breaks a contract this compiler depends on:
///
/// - sonic-rs into `serde_json::Value` is 14.0 ms (-23%) but rounds a large integer default to
///   `1.2345678901234568e+29`, and accepts duplicate object keys as last-wins.
/// - sonic-rs' own DOM is 4.2 ms — the ceiling, reachable only by changing what the loader, the
///   parser and the IR all consume — and still accepts duplicate keys.
/// - simd-json's own DOM loses key order on objects past ~40 keys, which `preserve_order` exists
///   to guarantee because emitted output depends on it.
///
/// Number exactness is not a nicety here: `default`, `enum`, `const`, `minimum`, `maximum` and
/// `multipleOf` all carry numbers that reach generated TypeScript. Only this path keeps all of
/// exact numbers, key order, duplicate-key rejection, and line/column error positions.
fn parse_json(raw: &[u8], source_id: &str) -> Result<Value, Diagnostic> {
    serde_json::from_slice::<DedupValue>(raw)
        .map(|value| value.0)
        .map_err(|error| {
            input_error(
                CODE_DOCUMENT_PARSE,
                format!("invalid JSON document: {error}"),
                Some(source_id),
                None,
            )
            .with_location(to_u32(error.line()), to_u32(error.column()))
        })
}

struct DedupValue(Value);

impl<'de> Deserialize<'de> for DedupValue {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(DedupValueVisitor)
    }
}

struct DedupValueVisitor;

impl<'de> Visitor<'de> for DedupValueVisitor {
    type Value = DedupValue;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
        Ok(DedupValue(Value::Bool(value)))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E> {
        Ok(DedupValue(Value::Number(value.into())))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E> {
        Ok(DedupValue(Value::Number(value.into())))
    }

    fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
        Ok(DedupValue(Value::String(value.to_owned())))
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(DedupValue(Value::Null))
    }

    fn visit_seq<A>(self, mut sequence: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut values = Vec::new();
        while let Some(value) = sequence.next_element::<DedupValue>()? {
            values.push(value.0);
        }
        Ok(DedupValue(Value::Array(values)))
    }

    fn visit_map<A>(self, mapping: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        // Delegate to `build_map_value`, which is generic over the error type but NOT over the
        // `MapAccess` type. serde_json drives `visit_map` with two different concrete `MapAccess`
        // implementations that share one `Error` type: `SliceRead` for real JSON objects and
        // `NumberDeserializer` for the arbitrary-precision number token. Both collapse onto a
        // single `build_map_value::<serde_json::Error>` instantiation whose runtime coverage is
        // the union of the object and number paths — so no monomorphization leaves the
        // number-token branch (or the object branch) permanently unexecuted, which is what makes
        // the file's line coverage measurable at 100%.
        let mut driver = MapAccessDriver(mapping);
        build_map_value(&mut driver).map(DedupValue)
    }
}

/// Type-erased view of a serde `MapAccess` over the exact key/value shapes `build_map_value`
/// consumes: string keys, a raw string value for the number token, and recursive `DedupValue`
/// values. Erasing the `MapAccess` type (keeping only its `Error`) is what lets `build_map_value`
/// stay non-generic in the map access and thus be a single instantiation per error type.
trait DedupMapAccess<E> {
    fn next_key(&mut self) -> Result<Option<String>, E>;
    fn next_value_string(&mut self) -> Result<String, E>;
    fn next_value(&mut self) -> Result<Value, E>;
}

struct MapAccessDriver<A>(A);

impl<'de, A> DedupMapAccess<A::Error> for MapAccessDriver<A>
where
    A: MapAccess<'de>,
{
    fn next_key(&mut self) -> Result<Option<String>, A::Error> {
        self.0.next_key::<String>()
    }

    fn next_value_string(&mut self) -> Result<String, A::Error> {
        self.0.next_value::<String>()
    }

    fn next_value(&mut self) -> Result<Value, A::Error> {
        self.0.next_value::<DedupValue>().map(|value| value.0)
    }
}

/// Builds a `Value` from a JSON map, rejecting duplicate object keys and decoding the
/// arbitrary-precision number token. Generic over the error type only, so serde_json's
/// object-parsing and number-token map accesses reuse one instantiation.
#[inline(always)]
fn build_map_value<E>(access: &mut dyn DedupMapAccess<E>) -> Result<Value, E>
where
    E: serde::de::Error,
{
    let Some(first_key) = access.next_key()? else {
        return Ok(Value::Object(serde_json::Map::new()));
    };
    if first_key == SERDE_JSON_NUMBER_TOKEN {
        let raw_token = access.next_value_string()?;
        let number = serde_json::Number::from_str(&raw_token).map_err(E::custom)?;
        return Ok(Value::Number(number));
    }

    let mut values = serde_json::Map::new();
    let first_value = access.next_value()?;
    values.insert(first_key, first_value);
    while let Some(key) = access.next_key()? {
        match values.entry(key) {
            serde_json::map::Entry::Occupied(entry) => {
                return Err(E::custom(format!("duplicate object key '{}'", entry.key())));
            }
            serde_json::map::Entry::Vacant(entry) => {
                let value = access.next_value()?;
                entry.insert(value);
            }
        }
    }
    Ok(Value::Object(values))
}

fn parse_yaml(raw: &[u8], source_id: &str) -> Result<Value, Diagnostic> {
    let source = std::str::from_utf8(raw).map_err(|error| {
        input_error(
            CODE_DOCUMENT_PARSE,
            format!("YAML document is not UTF-8: {error}"),
            Some(source_id),
            None,
        )
    })?;
    let source = source.trim_prefix('\u{feff}');
    parse_yaml_document_value(source).map_err(|error| {
        input_error(
            CODE_DOCUMENT_PARSE,
            format!("invalid YAML document: {}", error.message),
            Some(source_id),
            None,
        )
        .with_location(error.line, error.col)
    })
}

fn logical_source_id(
    canonical_path: &Path,
    workspace_root: &Path,
    allow_roots: &[AllowRoot],
) -> Result<String, Diagnostic> {
    let (prefix, suffix) = authorize_path(canonical_path, workspace_root, allow_roots)
        .map_err(|message| input_error(CODE_REF_ESCAPE, message, None, None))?;
    let encoded = encode_relative_path(suffix)
        .map_err(|message| input_error(CODE_NON_UNICODE_PATH, message, None, None))?;
    Ok(format!("{prefix}/{encoded}"))
}

fn authorize_path<'a>(
    canonical_path: &'a Path,
    workspace_root: &'a Path,
    allow_roots: &'a [AllowRoot],
) -> Result<(String, &'a Path), String> {
    if let Ok(suffix) = canonical_path.strip_prefix(workspace_root) {
        return Ok(("workspace".to_owned(), suffix));
    }

    let mut selected: Option<(usize, &AllowRoot)> = None;
    let mut selected_length = 0;
    for (index, root) in allow_roots.iter().enumerate() {
        if canonical_path.starts_with(&root.canonical_path) {
            let length = root.canonical_path.components().count();
            if selected.is_none() || length > selected_length {
                selected = Some((index, root));
                selected_length = length;
            }
        }
    }
    if let Some((index, root)) = selected {
        // `selected` is assigned only by the `starts_with` branch above.
        let suffix = canonical_path
            .strip_prefix(&root.canonical_path)
            .expect("the selected allow root is a prefix of the canonical path");
        return Ok((format!("allow/{index}"), suffix));
    }

    Err(format!(
        "local reference '{}' escapes workspaceRoot and every local.allowPaths root",
        canonical_path.display()
    ))
}

fn encode_relative_path(path: &Path) -> Result<String, String> {
    let mut encoded_segments = Vec::new();
    for component in path.components() {
        let Component::Normal(segment) = component else {
            continue;
        };
        let segment = segment.to_str().ok_or_else(|| {
            format!(
                "canonical document path '{}' is not valid Unicode",
                path.display()
            )
        })?;
        let mut encoded = String::new();
        for byte in segment.as_bytes() {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'~' | b'-') {
                encoded.push(char::from(*byte));
            } else {
                encoded.push('%');
                encoded.push(char::from(HEX_DIGITS[usize::from(byte >> 4)]));
                encoded.push(char::from(HEX_DIGITS[usize::from(byte & 0x0f)]));
            }
        }
        encoded_segments.push(encoded);
    }
    Ok(encoded_segments.join("/"))
}

/// Joins a reference onto a base URI without asking whether the result is retrievable.
///
/// `$id` names a schema resource; it is not a request to fetch one. A bundled document that
/// identifies its resources with `https://` URIs resolves entirely in memory, so the scheme check
/// belongs at the point something is actually read — `retrieval_from_url`, which every path that
/// reaches a document goes through.
fn resolve_identity_uri(
    base: &Url,
    reference: &str,
    source_id: Option<&str>,
    pointer: Option<&str>,
) -> Result<Url, Diagnostic> {
    base.join(reference).map_err(|error| {
        input_error(
            CODE_INVALID_REFERENCE,
            format!("invalid URI reference '{reference}': {error}"),
            source_id,
            pointer,
        )
    })
}

// The stand-in conversions below are compiled for the browser, and for tests everywhere.
//
// `Url::from_file_path` and `Url::to_file_path` are gated on `any(unix, windows, redox, wasi,
// hermit)` and no cargo feature re-enables them, so `wasm32-unknown-unknown` has to be served some
// other way. Everywhere else `url` stays the definition rather than a reference implementation:
// its Windows half maps a drive prefix to `/C:`, runs a UNC server through IDNA host parsing, and
// encodes with a different set — none of which this crate can reproduce faithfully.
// `file_url_conversion_agrees_with_the_url_crate` is what holds the two to the same answer.

/// The bytes `Url::from_file_path` percent-encodes a path component with: the WHATWG special path
/// segment set, plus every non-ASCII byte. Restated rather than borrowed, because the set is
/// private to `url`.
#[cfg(any(test, all(target_family = "wasm", not(target_os = "wasi"))))]
fn must_percent_encode(byte: u8) -> bool {
    !byte.is_ascii()
        || byte.is_ascii_control()
        || matches!(
            byte,
            b' ' | b'"' | b'<' | b'>' | b'`' | b'#' | b'?' | b'{' | b'}' | b'/' | b'%' | b'\\'
        )
}

/// A path component's bytes. Only unix can offer them for a non-Unicode component; elsewhere a
/// component that is not UTF-8 has no representation, which the caller reports as a failure.
#[cfg(all(unix, any(test, all(target_family = "wasm", not(target_os = "wasi")))))]
fn component_bytes(segment: &OsStr) -> Option<&[u8]> {
    use std::os::unix::ffi::OsStrExt;
    Some(segment.as_bytes())
}

#[cfg(all(
    not(unix),
    any(test, all(target_family = "wasm", not(target_os = "wasi")))
))]
fn component_bytes(segment: &OsStr) -> Option<&[u8]> {
    segment.to_str().map(str::as_bytes)
}

/// The inverse, subject to the same limit.
#[cfg(all(unix, any(test, all(target_family = "wasm", not(target_os = "wasi")))))]
fn path_from_bytes(bytes: Vec<u8>) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
}

#[cfg(all(
    not(unix),
    any(test, all(target_family = "wasm", not(target_os = "wasi")))
))]
fn path_from_bytes(bytes: Vec<u8>) -> Option<PathBuf> {
    String::from_utf8(bytes).ok().map(PathBuf::from)
}

/// A document's retrieval URI, which `$ref`s resolve against.
#[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
fn file_url(path: &Path) -> Result<Url, String> {
    Url::from_file_path(path).map_err(|()| {
        format!(
            "local document path '{}' cannot be represented as a file URI",
            path.display()
        )
    })
}

#[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
fn file_url(path: &Path) -> Result<Url, String> {
    portable_file_url(path)
}

/// The browser's stand-in for `Url::from_file_path`, holding to its unix shape byte for byte.
#[cfg(any(test, all(target_family = "wasm", not(target_os = "wasi"))))]
fn portable_file_url(path: &Path) -> Result<Url, String> {
    let unrepresentable = || {
        format!(
            "local document path '{}' cannot be represented as a file URI",
            path.display()
        )
    };
    if !is_rooted(path) {
        return Err(unrepresentable());
    }
    let mut serialization = String::from("file://");
    let mut empty = true;
    // The root component is skipped because the separator below reintroduces it.
    for component in path.components().skip(1) {
        empty = false;
        serialization.push('/');
        let bytes = component_bytes(component.as_os_str()).ok_or_else(unrepresentable)?;
        for byte in bytes {
            if must_percent_encode(*byte) {
                serialization.push('%');
                serialization.push(char::from(HEX_DIGITS[usize::from(byte >> 4)]));
                serialization.push(char::from(HEX_DIGITS[usize::from(byte & 0x0f)]));
            } else {
                serialization.push(char::from(*byte));
            }
        }
    }
    if empty {
        // A URL's path is never empty.
        serialization.push('/');
    }
    // Every byte that could end a path segment early is percent-encoded above, so what is left is
    // a well-formed `file://` URL by construction and the parser has nothing to reject.
    Ok(Url::parse(&serialization).expect("a percent-encoded absolute path is a file URL"))
}

/// The local path a `file` URL names.
#[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
fn file_path_from_url(url: &Url) -> Option<PathBuf> {
    url.to_file_path().ok()
}

#[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
fn file_path_from_url(url: &Url) -> Option<PathBuf> {
    portable_file_path_from_url(url)
}

#[cfg(any(test, all(target_family = "wasm", not(target_os = "wasi"))))]
/// The browser's stand-in for `Url::to_file_path`, for a URL already known to use the `file`
/// scheme.
///
/// Mirrors `Url::to_file_path`: a host other than an empty one or `localhost` is refused, and a
/// trailing Windows drive letter grows the slash that makes it a directory. That last rule fires on
/// every platform in `url`, so it fires here too.
fn portable_file_path_from_url(url: &Url) -> Option<PathBuf> {
    match url.host() {
        None => {}
        Some(url::Host::Domain("localhost")) => {}
        Some(_) => return None,
    }
    let mut bytes = Vec::with_capacity(url.path().len());
    for segment in url.path_segments()? {
        bytes.push(b'/');
        percent_decode_segment(segment.as_bytes(), &mut bytes);
    }
    if bytes.len() > 2
        && bytes[bytes.len() - 2].is_ascii_alphabetic()
        && matches!(bytes[bytes.len() - 1], b':' | b'|')
    {
        bytes.push(b'/');
    }
    path_from_bytes(bytes)
}

#[cfg(any(test, all(target_family = "wasm", not(target_os = "wasi"))))]
/// Percent-decodes one path segment onto `decoded`, leniently.
///
/// `url` leaves a malformed escape as literal bytes rather than rejecting it, and a path segment
/// never contains an unencoded `/` — it was split on one — so this is byte-wise with no separator
/// to preserve. Distinct from [`percent_decode`], which decodes a URI fragment and does reject.
///
/// Appends rather than returning, because the caller is assembling one path out of every segment
/// and a `Vec` per segment is an allocation per `$ref` resolved.
fn percent_decode_segment(segment: &[u8], decoded: &mut Vec<u8>) {
    let mut index = 0;
    while index < segment.len() {
        let escape = (segment[index] == b'%' && index.saturating_add(2) < segment.len())
            .then(|| {
                let high = hex_value(segment[index + 1])?;
                let low = hex_value(segment[index + 2])?;
                Some((high << 4) | low)
            })
            .flatten();
        match escape {
            Some(byte) => {
                decoded.push(byte);
                index = index.saturating_add(3);
            }
            None => {
                decoded.push(segment[index]);
                index = index.saturating_add(1);
            }
        }
    }
}

/// What a resolved reference URI names, once identity has failed to answer it.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Retrieval {
    /// A document the configured source reads.
    File(PathBuf),
    /// A document the host retrieves, addressed by the URI without its fragment.
    Remote(Url),
}

impl Retrieval {
    /// How the target is written in a diagnostic.
    fn display(&self) -> Cow<'_, str> {
        match self {
            Self::File(path) => path.display().to_string().into(),
            Self::Remote(url) => url.as_str().into(),
        }
    }
}

/// Classifies a URI that has to be read, by the only two schemes anything can read.
///
/// `origin` is the referring document's, and it narrows the set: a document retrieved over the
/// network may reference the network, never the filesystem. Without that, a retrieved document
/// chooses which local files are read and copied into generated code — bounded by the path
/// authorization, but no longer directed by the person who configured it.
fn retrieval_from_url(
    url: &Url,
    origin: Origin,
    source_id: Option<&str>,
    pointer: Option<&str>,
) -> Result<Retrieval, Diagnostic> {
    match url.scheme() {
        "file" if origin == Origin::Retrieved => Err(input_error(
            CODE_LOCAL_FROM_RETRIEVED,
            format!(
                "a document retrieved over the network may not reference the local filesystem: '{}'",
                url.as_str()
            ),
            source_id,
            pointer,
        )),
        "file" => file_path_from_url(url).map(Retrieval::File).ok_or_else(|| {
            input_error(
                CODE_INVALID_REFERENCE,
                format!("file URI '{}' is not a local filesystem path", url.as_str()),
                source_id,
                pointer,
            )
        }),
        "http" | "https" => {
            let mut retrievable = url.clone();
            retrievable.set_fragment(None);
            Ok(Retrieval::Remote(retrievable))
        }
        scheme => Err(input_error(
            CODE_INVALID_REFERENCE,
            format!(
                "URI scheme '{scheme}' names no document that can be read: '{}'",
                url.as_str()
            ),
            source_id,
            pointer,
        )),
    }
}

fn pointer_from_url(
    url: &Url,
    source_id: Option<&str>,
    pointer: Option<&str>,
) -> Result<String, Diagnostic> {
    let Some(fragment) = url.fragment() else {
        return Ok(String::new());
    };
    let decoded = percent_decode(fragment)
        .map_err(|message| input_error(CODE_INVALID_REFERENCE, message, source_id, pointer))?;
    if !decoded.is_empty() && !decoded.starts_with('/') {
        return Err(input_error(
            CODE_INVALID_REFERENCE,
            format!("URI fragment '#{decoded}' is not a JSON Pointer"),
            source_id,
            pointer,
        ));
    }
    validate_pointer(&decoded)
        .map_err(|message| input_error(CODE_INVALID_REFERENCE, message, source_id, pointer))?;
    Ok(decoded)
}

fn registered_anchor_location(
    url: &Url,
    anchors: &AnchorRegistry,
    source_id: Option<&str>,
    pointer: Option<&str>,
) -> Result<Option<NodeLocation>, Diagnostic> {
    if anchors.is_empty() {
        return Ok(None);
    }
    let Some(fragment) = url.fragment() else {
        return Ok(None);
    };
    if fragment.is_empty() || fragment.starts_with('/') {
        return Ok(None);
    }
    let name = percent_decode(fragment)
        .map_err(|message| input_error(CODE_INVALID_REFERENCE, message, source_id, pointer))?;
    if name.is_empty() || name.starts_with('/') {
        return Ok(None);
    }
    Ok(anchors.get(&(resource_base_uri(url), name)).cloned())
}

/// The URI a reference that reached `document` by its retrieval URI names inside it.
///
/// A document declaring `$self` keys its anchors by that URI, so a reference written against where the document was retrieved from is moved onto it, fragment and all, before an anchor is looked up.
fn rebased_on_self<'url>(document: &Document, target_url: &'url Url) -> Cow<'url, Url> {
    match &document.self_uri {
        None => Cow::Borrowed(target_url),
        Some(self_uri) => {
            let mut rebased = self_uri.clone();
            rebased.set_fragment(target_url.fragment());
            Cow::Owned(rebased)
        }
    }
}

fn pointer_or_anchor(
    url: &Url,
    doc_id: DocId,
    anchors: &AnchorRegistry,
    source_id: Option<&str>,
    pointer: Option<&str>,
) -> Result<NodeLocation, Diagnostic> {
    let Some(fragment) = url.fragment() else {
        return Ok(NodeLocation {
            doc_id,
            json_pointer: String::new(),
        });
    };
    if fragment.is_empty() || fragment.starts_with('/') {
        return Ok(NodeLocation {
            doc_id,
            json_pointer: pointer_from_url(url, source_id, pointer)?,
        });
    }
    let name = percent_decode(fragment)
        .map_err(|message| input_error(CODE_INVALID_REFERENCE, message, source_id, pointer))?;
    if name.is_empty() || name.starts_with('/') {
        validate_pointer(&name)
            .map_err(|message| input_error(CODE_INVALID_REFERENCE, message, source_id, pointer))?;
        return Ok(NodeLocation {
            doc_id,
            json_pointer: name,
        });
    }
    anchors
        .get(&(resource_base_uri(url), name.clone()))
        .cloned()
        .ok_or_else(|| {
            input_error(
                CODE_INVALID_REFERENCE,
                format!("no $anchor '{name}' in the target resource"),
                source_id,
                pointer,
            )
        })
}

pub(crate) fn percent_decode(value: &str) -> Result<String, String> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index.saturating_add(2) >= bytes.len() {
                return Err(format!("invalid percent escape in URI fragment '#{value}'"));
            }
            let high = hex_value(bytes[index + 1]);
            let low = hex_value(bytes[index + 2]);
            let (Some(high), Some(low)) = (high, low) else {
                return Err(format!("invalid percent escape in URI fragment '#{value}'"));
            };
            decoded.push((high << 4) | low);
            index = index.saturating_add(3);
        } else {
            decoded.push(bytes[index]);
            index = index.saturating_add(1);
        }
    }
    String::from_utf8(decoded).map_err(|_| format!("URI fragment '#{value}' is not valid UTF-8"))
}

const fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

pub(crate) fn evaluate_pointer<'a>(value: &'a Value, pointer: &str) -> Result<&'a Value, String> {
    validate_pointer(pointer)?;
    evaluate_pointer_trusted(value, pointer)
}

/// Resolves a pointer that is escaped-by-construction — built by `append_pointer`
/// during the walk, or already validated at the `$ref`/external boundary — so it
/// skips the standalone `validate_pointer` pass that the untrusted `evaluate_pointer`
/// entry point keeps. Callers passing an externally supplied pointer MUST go through
/// `evaluate_pointer`; this variant assumes a well-formed pointer and reports only
/// resolution failures, not escape/format ones.
fn evaluate_pointer_trusted<'a>(value: &'a Value, pointer: &str) -> Result<&'a Value, String> {
    if pointer.is_empty() {
        return Ok(value);
    }
    let mut current = value;
    for encoded_token in pointer[1..].split('/') {
        let token = unescape_pointer_token_borrowed(encoded_token)?;
        current = match current {
            Value::Object(object) => object
                .get(token.as_ref())
                .ok_or_else(|| format!("JSON Pointer '{pointer}' does not resolve"))?,
            Value::Array(array) => {
                if token.is_empty()
                    || (token.len() > 1 && token.starts_with('0'))
                    || !token.bytes().all(|byte| byte.is_ascii_digit())
                {
                    return Err(format!("JSON Pointer '{pointer}' does not resolve"));
                }
                let index = token
                    .parse::<usize>()
                    .map_err(|_| format!("JSON Pointer '{pointer}' does not resolve"))?;
                array
                    .get(index)
                    .ok_or_else(|| format!("JSON Pointer '{pointer}' does not resolve"))?
            }
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {
                return Err(format!("JSON Pointer '{pointer}' does not resolve"));
            }
        };
    }
    Ok(current)
}

pub(crate) fn validate_pointer(pointer: &str) -> Result<(), String> {
    if pointer.is_empty() {
        return Ok(());
    }
    if !pointer.starts_with('/') {
        return Err(format!("'{pointer}' is not a JSON Pointer"));
    }
    for token in pointer[1..].split('/') {
        unescape_pointer_token(token)?;
    }
    Ok(())
}

fn unescape_pointer_token(token: &str) -> Result<String, String> {
    unescape_pointer_token_borrowed(token).map(Cow::into_owned)
}

/// Decodes a single JSON Pointer token, borrowing the input unchanged when it
/// holds no `~` escape so the walk pays no allocation for the common token; only
/// a genuinely escaped token allocates to expand `~0`/`~1`.
pub(crate) fn unescape_pointer_token_borrowed(token: &str) -> Result<Cow<'_, str>, String> {
    if !token.contains('~') {
        return Ok(Cow::Borrowed(token));
    }
    let mut result = String::with_capacity(token.len());
    let mut chars = token.chars();
    while let Some(character) = chars.next() {
        if character != '~' {
            result.push(character);
            continue;
        }
        match chars.next() {
            Some('0') => result.push('~'),
            Some('1') => result.push('/'),
            _ => return Err(format!("invalid JSON Pointer escape in token '{token}'")),
        }
    }
    Ok(Cow::Owned(result))
}

pub(crate) fn append_pointer(pointer: &str, token: &str) -> String {
    let mut result = String::with_capacity(pointer.len() + 1 + token.len());
    result.push_str(pointer);
    push_pointer_token(&mut result, token);
    result
}

pub(crate) fn push_pointer_token(pointer: &mut String, token: &str) {
    pointer.push('/');
    for character in token.chars() {
        match character {
            '~' => pointer.push_str("~0"),
            '/' => pointer.push_str("~1"),
            _ => pointer.push(character),
        }
    }
}

pub(crate) fn push_pointer_index(pointer: &mut String, index: usize) {
    push_pointer_token(pointer, index.format_into(&mut NumBuffer::new()));
}

pub(crate) fn append_pointer_index(pointer: &str, index: usize) -> String {
    append_pointer(pointer, index.format_into(&mut NumBuffer::new()))
}

pub(crate) fn array_child_context(context: WalkContext) -> WalkContext {
    match context {
        WalkContext::Schema | WalkContext::SchemaArray => WalkContext::Schema,
        WalkContext::NonSchema
        | WalkContext::Example
        | WalkContext::NonSchemaMap
        | WalkContext::ExampleMap
        | WalkContext::CallbackMap
        | WalkContext::LinkMap
        | WalkContext::Link => WalkContext::NonSchema,
        WalkContext::SchemaMap
        | WalkContext::Swagger2Object
        | WalkContext::Swagger2Headers
        | WalkContext::Swagger2Header
        | WalkContext::Skip => WalkContext::Skip,
    }
}

/// Whether a compile under the entry document's OpenAPI line reads a Media Type Object's `itemSchema` as a schema. It is an OpenAPI 3.2 field, and an earlier document's `itemSchema` is an ordinary value the parser reports and ignores, so its `$id`s and anchors claim nothing.
pub(crate) fn reads_item_schema(entry_version: Option<OasVersion>) -> bool {
    entry_version.is_some_and(|version| version >= OasVersion::V3_2)
}

pub(crate) fn child_context(
    context: WalkContext,
    pointer: &str,
    name: &str,
    value: &Value,
    item_schema: bool,
) -> WalkContext {
    match context {
        WalkContext::SchemaMap => WalkContext::Schema,
        WalkContext::SchemaArray => WalkContext::Schema,
        WalkContext::Skip => WalkContext::Skip,
        WalkContext::NonSchemaMap => WalkContext::NonSchema,
        WalkContext::ExampleMap => WalkContext::Example,
        WalkContext::CallbackMap => WalkContext::NonSchemaMap,
        WalkContext::LinkMap => WalkContext::Link,
        WalkContext::Swagger2Headers => WalkContext::Swagger2Header,
        WalkContext::Swagger2Object if name == "schema" => WalkContext::Schema,
        WalkContext::Swagger2Object if name == "headers" && value.is_object() => {
            WalkContext::Swagger2Headers
        }
        WalkContext::Swagger2Object | WalkContext::Swagger2Header => {
            if name == "items" && value.is_object() {
                WalkContext::Schema
            } else {
                WalkContext::Skip
            }
        }
        // `serializedValue` is data too, but a string, which the walk never descends into.
        WalkContext::Example if name == "dataValue" => WalkContext::Skip,
        WalkContext::Link if matches!(name, "parameters" | "requestBody") => WalkContext::Skip,
        WalkContext::NonSchema | WalkContext::Example | WalkContext::Link => {
            // A Specification Extension's value is data; one a `$ref` names is walked through that reference. A map member named `x-…` is the object the map holds, so this applies to fixed fields only.
            if name.starts_with("x-") {
                WalkContext::Skip
            } else if name == "schema" || (item_schema && name == "itemSchema") {
                WalkContext::Schema
            } else if name == "schemas" && pointer == "/components" {
                WalkContext::SchemaMap
            } else if matches!(name, "example" | "value") {
                WalkContext::Skip
            } else if !value.is_object() {
                WalkContext::NonSchema
            } else if name == "examples" {
                WalkContext::ExampleMap
            } else if name == "callbacks" {
                WalkContext::CallbackMap
            } else if name == "links" {
                WalkContext::LinkMap
            } else if matches!(
                name,
                "paths"
                    | "webhooks"
                    | "responses"
                    | "parameters"
                    | "requestBodies"
                    | "headers"
                    | "securitySchemes"
                    | "pathItems"
                    | "mediaTypes"
                    | "content"
                    | "encoding"
                    | "additionalOperations"
                    | "variables"
            ) {
                WalkContext::NonSchemaMap
            } else {
                WalkContext::NonSchema
            }
        }
        WalkContext::Schema => {
            if matches!(
                name,
                "properties" | "patternProperties" | "dependentSchemas" | "$defs" | "definitions"
            ) {
                WalkContext::SchemaMap
            } else if matches!(name, "allOf" | "anyOf" | "oneOf" | "prefixItems") {
                WalkContext::SchemaArray
            } else if matches!(
                name,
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
                    | "contentSchema"
            ) && matches!(value, Value::Object(_) | Value::Bool(_) | Value::Array(_))
            {
                if matches!(value, Value::Array(_)) {
                    WalkContext::SchemaArray
                } else {
                    WalkContext::Schema
                }
            } else {
                WalkContext::Skip
            }
        }
    }
}

fn input_error(
    code: &'static str,
    message: impl Into<String>,
    source_id: Option<&str>,
    pointer: Option<&str>,
) -> Diagnostic {
    attach_source_pointer(Diagnostic::input(code, message), source_id, pointer)
}

fn io_error(
    code: &'static str,
    message: impl Into<String>,
    source_id: Option<&str>,
    pointer: Option<&str>,
) -> Diagnostic {
    attach_source_pointer(Diagnostic::config(code, message), source_id, pointer)
}

fn attach_source_pointer(
    mut diagnostic: Diagnostic,
    source_id: Option<&str>,
    pointer: Option<&str>,
) -> Diagnostic {
    if let Some(source_id) = source_id {
        diagnostic = diagnostic.with_source(source_id);
    }
    if let Some(pointer) = pointer {
        diagnostic = diagnostic.with_json_pointer(pointer);
    }
    diagnostic
}

fn limit_error(code: &'static str, name: &str, value: u64, source_id: &str) -> Diagnostic {
    input_error(
        code,
        format!("limits.{name} ({value}) exceeded while loading '{source_id}'"),
        Some(source_id),
        None,
    )
}

fn to_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::sync::Arc;

    use serde_json::json;
    use tempfile::TempDir;

    use crate::source::RemoteFetcher;

    /// A path corpus covering every rule in the encode set, plus the shapes `url`'s own conversion
    /// treats specially: a bare root, a trailing drive letter, and a component that is already an
    /// escape.
    fn file_url_corpus() -> Vec<PathBuf> {
        [
            "/",
            "/workspace/openapi.yaml",
            "/workspace/with space/openapi.yaml",
            "/workspace/with#hash/openapi.yaml",
            "/workspace/with?query/openapi.yaml",
            "/workspace/with%25percent/openapi.yaml",
            "/workspace/with%2Falready/openapi.yaml",
            "/workspace/with\"quote/openapi.yaml",
            "/workspace/with<angle>/openapi.yaml",
            "/workspace/with`backtick/openapi.yaml",
            "/workspace/with{brace}/openapi.yaml",
            "/workspace/with\\backslash/openapi.yaml",
            "/workspace/with\u{7f}delete/openapi.yaml",
            "/workspace/\u{3042}\u{3044}/openapi.yaml",
            "/workspace/emoji\u{1f600}/openapi.yaml",
            "/workspace/trailing/",
            "/tmp/C:",
            "/tmp/c|",
            "/workspace/..hidden/openapi.yaml",
            "/workspace/a.b.c/openapi.yaml",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect()
    }

    /// Byte strings a UTF-8-only conversion cannot represent, which is why the byte extraction is
    /// `cfg(unix)` rather than `to_str`.
    #[cfg(unix)]
    fn non_unicode_paths() -> Vec<PathBuf> {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let mut paths = Vec::new();
        // A deterministic byte spray, so the corpus covers escapes no hand-picked literal would.
        let mut state: u64 = 0x2545_f491_4f6c_dd1d;
        for _ in 0..256 {
            let mut bytes = b"/workspace/".to_vec();
            for _ in 0..12 {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                let byte = u8::try_from((state >> 33) & 0xff).expect("masked to one byte");
                // A NUL cannot appear in a path, and a separator would change the component count.
                if byte != 0 && byte != b'/' {
                    bytes.push(byte);
                }
            }
            paths.push(PathBuf::from(OsString::from_vec(bytes)));
        }
        paths
    }

    #[test]
    fn file_url_conversion_agrees_with_the_url_crate() {
        let mut corpus = file_url_corpus();
        #[cfg(unix)]
        corpus.extend(non_unicode_paths());

        for path in &corpus {
            // The label is built before the assert: a call evaluated only on failure is a region
            // the coverage gate counts and no passing run reaches.
            let shown = path.display().to_string();
            assert_eq!(
                portable_file_url(path).map_err(|_| ()),
                Url::from_file_path(path),
                "{shown}"
            );
        }

        // A relative path is not a file URI, and both say so.
        assert_eq!(
            portable_file_url(Path::new("relative/path")).map_err(|_| ()),
            Url::from_file_path("relative/path")
        );
    }

    #[test]
    fn file_path_conversion_agrees_with_the_url_crate() {
        let mut corpus = file_url_corpus();
        #[cfg(unix)]
        corpus.extend(non_unicode_paths());

        for path in &corpus {
            let url = Url::from_file_path(path).expect("an absolute path is a file URI");
            assert_eq!(
                portable_file_path_from_url(&url).ok_or(()),
                url.to_file_path(),
                "{url}"
            );
        }

        // The shapes that reach this function from a `$ref` rather than from a path.
        for raw in [
            "file:///workspace/openapi.yaml",
            "file://localhost/workspace/openapi.yaml",
            "file://elsewhere/workspace/openapi.yaml",
            "file:///workspace/%zz-not-an-escape/openapi.yaml",
            "file:///workspace/truncated%2",
            "file:///",
        ] {
            let url = Url::parse(raw).expect("parsable URL");
            assert_eq!(
                portable_file_path_from_url(&url).ok_or(()),
                url.to_file_path(),
                "{raw}"
            );
        }

        // Parsing folds a `localhost` file host to an empty one, but setting it does not, so this
        // is the only way the explicit `localhost` host reaches the conversion.
        let mut localhost = Url::parse("file:///workspace/openapi.yaml").expect("parsable URL");
        localhost
            .set_host(Some("localhost"))
            .expect("a file URL accepts a host");
        assert_eq!(localhost.host(), Some(url::Host::Domain("localhost")));
        assert_eq!(
            portable_file_path_from_url(&localhost).ok_or(()),
            localhost.to_file_path(),
            "{localhost}"
        );
        #[cfg(unix)]
        assert_eq!(
            portable_file_path_from_url(&localhost),
            Some(PathBuf::from("/workspace/openapi.yaml"))
        );
    }

    use super::*;
    use crate::config::{ResolvedConfig, load_single};
    use crate::diag::{Category, Severity};

    fn write(root: &Path, relative: &str, contents: &str) -> PathBuf {
        let path = root.join(relative);
        let parent = path
            .parent()
            .expect("joined fixture paths always have a parent");
        fs::create_dir_all(parent).expect("fixture parent should be created");
        fs::write(&path, contents).expect("fixture should be written");
        path
    }

    fn resolved_config(root: &Path, extra: &str) -> ResolvedConfig {
        fs::create_dir_all(root.join("workspace")).expect("workspace should be created");
        let config = format!(
            "schemaVersion: 1\nworkspaceRoot: workspace\ninput: {{ path: entry.yaml }}\noutput: generated\n{extra}"
        );
        let path = write(root, "oasts.yaml", &config);
        load_single(Some(&path), root).expect("fixture config should resolve")
    }

    fn resolved_json_config(root: &Path) -> ResolvedConfig {
        fs::create_dir_all(root.join("workspace")).expect("workspace should be created");
        let path = write(
            root,
            "oasts.yaml",
            "schemaVersion: 1\nworkspaceRoot: workspace\ninput: { path: entry.json }\noutput: generated\n",
        );
        load_single(Some(&path), root).expect("fixture config should resolve")
    }

    fn load_ok(config: &ResolvedConfig) -> DocumentGraph {
        let mut sink = DiagnosticSink::new();
        let graph =
            load_graph(config, &mut InputRecorder::off(), &mut sink).expect("graph should load");
        assert!(sink.as_slice().is_empty(), "{:#?}", sink.as_slice());
        graph
    }

    fn assert_load_code(config: &ResolvedConfig, code: &str) -> Diagnostic {
        let mut sink = DiagnosticSink::new();
        assert!(load_graph(config, &mut InputRecorder::off(), &mut sink).is_none());
        let diagnostic = sink
            .as_slice()
            .iter()
            .find(|diagnostic| diagnostic.code == code)
            .expect("expected loader diagnostic code")
            .clone();
        assert_eq!(diagnostic.category, Category::Input);
        assert_eq!(diagnostic.category.exit_code(), 1);
        diagnostic
    }

    #[test]
    fn declares_identifier_matches_every_dollar_spelling() {
        // The dollar as the unicode escape (JSON, and YAML double-quoted) and as the YAML
        // hex escape, spelled here so the test cannot silently degrade to a literal dollar.
        const UNICODE_ESCAPE: &str = "\\u0024";
        const HEX_ESCAPE: &str = "\\x24";
        for spelling in ["$", UNICODE_ESCAPE, HEX_ESCAPE] {
            for identifier in ["anchor", "dynamicAnchor", "recursiveAnchor", "id"] {
                let raw = format!("{{\"{spelling}{identifier}\": \"a\"}}");
                assert!(declares_identifier(raw.as_bytes()), "{raw}");
            }
        }
    }

    #[test]
    fn declares_identifier_rejects_near_misses() {
        for raw in [
            // A dollar that starts an unrelated keyword.
            "{\"$ref\": \"#/x\"}",
            // A backslash escape whose code point is not the dollar.
            "{\"\\u0041nchor\": \"a\"}",
            // A dollar spelling with no room left for a suffix.
            "$",
            // The suffixes alone, unprefixed.
            "{\"id\": 1, \"anchor\": 2}",
            "",
        ] {
            assert!(!declares_identifier(raw.as_bytes()), "{raw}");
        }
    }

    #[test]
    fn authorize_path_prefers_the_most_specific_allow_root() {
        let file = Path::new("/allow/nested/doc.yaml");
        let workspace = Path::new("/elsewhere");
        for (roots, expected_index) in [
            (["/allow", "/allow/nested"], 1),
            (["/allow/nested", "/allow"], 0),
        ] {
            let roots = roots.map(|root| AllowRoot {
                canonical_path: PathBuf::from(root),
            });
            let (prefix, suffix) =
                authorize_path(file, workspace, &roots).expect("allow root should match");
            assert_eq!(prefix, format!("allow/{expected_index}"));
            assert_eq!(suffix, Path::new("doc.yaml"));
        }
    }

    #[test]
    fn dedup_value_deserializes_from_a_string_deserializer() {
        // serde monomorphizes this instantiation from the magic-number plumbing even though
        // from_slice never drives it; exercise it so the string path stays verified.
        use serde::de::IntoDeserializer;
        let deserializer: serde::de::value::StringDeserializer<serde_json::Error> =
            "text".to_owned().into_deserializer();
        let DedupValue(value) = DedupValue::deserialize(deserializer).expect("string input");
        assert_eq!(value, Value::String("text".to_owned()));
    }

    #[test]
    fn dedup_visitor_scalar_methods_build_values() {
        // With arbitrary_precision every number reaches the visitor as the private-token map, so
        // the plain scalar hooks are unreachable through from_slice — exercise them directly.
        type E = serde_json::Error;
        assert_eq!(
            DedupValueVisitor.visit_bool::<E>(true).expect("bool").0,
            Value::Bool(true)
        );
        assert_eq!(
            DedupValueVisitor.visit_i64::<E>(-5).expect("i64").0,
            Value::Number((-5i64).into())
        );
        assert_eq!(
            DedupValueVisitor.visit_u64::<E>(7).expect("u64").0,
            Value::Number(7u64.into())
        );
        assert_eq!(
            DedupValueVisitor.visit_str::<E>("s").expect("str").0,
            Value::String("s".to_owned())
        );
        assert_eq!(
            DedupValueVisitor.visit_unit::<E>().expect("unit").0,
            Value::Null
        );
    }

    #[test]
    fn dedup_visitor_expecting_names_a_json_value() {
        // serde only consults `expecting` on type-mismatch paths, and DedupValue accepts every
        // JSON shape, so the deserializer can never reach it — exercise it directly.
        struct Expecting;
        impl fmt::Display for Expecting {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                DedupValueVisitor.expecting(formatter)
            }
        }
        assert_eq!(Expecting.to_string(), "a JSON value");
    }

    #[test]
    fn json_duplicate_object_key_is_fatal() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.json",
            "{\n  \"a\": 1,\n  \"a\": 2\n}\n",
        );
        let config = resolved_json_config(directory.path());
        let mut sink = DiagnosticSink::new();

        assert!(load_graph(&config, &mut InputRecorder::off(), &mut sink).is_none());
        assert_eq!(sink.as_slice().len(), 1);
        let diagnostic = &sink.as_slice()[0];
        assert_eq!(diagnostic.code, CODE_DOCUMENT_PARSE);
        assert_eq!(diagnostic.severity, Severity::Error);
        assert!(diagnostic.message.contains("invalid JSON document"));
        assert!(diagnostic.message.contains("duplicate object key 'a'"));
        assert!(diagnostic.line.is_some());
        assert!(diagnostic.col.is_some());
    }

    #[test]
    fn json_duplicate_key_in_nested_object_is_fatal() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.json",
            r#"{"outer":[{"nested":{"a":1,"a":2}}]}"#,
        );
        let config = resolved_json_config(directory.path());

        let diagnostic = assert_load_code(&config, CODE_DOCUMENT_PARSE);

        assert!(diagnostic.message.contains("invalid JSON document"));
        assert!(diagnostic.message.contains("duplicate object key 'a'"));
    }

    #[test]
    fn json_same_key_in_sibling_objects_is_fine() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.json",
            r#"[{"a":1,"nested":{"a":3}},{"a":2,"nested":{"a":4}}]"#,
        );
        let config = resolved_json_config(directory.path());

        let graph = load_ok(&config);

        assert_eq!(graph.entry().value[0]["a"], 1);
        assert_eq!(graph.entry().value[1]["nested"]["a"], 4);
    }

    #[test]
    fn json_arbitrary_precision_number_roundtrips() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.json",
            r#"{"hugeFloat":1e999,"hugeInteger":123456789012345678901234567890}"#,
        );
        let config = resolved_json_config(directory.path());

        let graph = load_ok(&config);
        let document = &graph.entry().value;

        assert_eq!(
            document["hugeFloat"].as_number().map(ToString::to_string),
            Some("1e+999".to_owned())
        );
        assert_eq!(
            document["hugeInteger"].as_number().map(ToString::to_string),
            Some("123456789012345678901234567890".to_owned())
        );
    }

    #[test]
    fn json_value_visitor_describes_expected_input() {
        let error = <serde::de::value::Error as serde::de::Error>::invalid_type(
            serde::de::Unexpected::Other("non-JSON input"),
            &DedupValueVisitor,
        );

        assert_eq!(
            error.to_string(),
            "invalid type: non-JSON input, expected a JSON value"
        );
    }

    #[test]
    fn loads_multifile_graph_and_resolves_nested_references() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    Pet:\n      $ref: ./schemas/pet.yaml#/Pet\n",
        );
        write(
            directory.path(),
            "workspace/schemas/pet.yaml",
            "Pet:\n  type: object\n  properties:\n    friend:\n      $ref: nested.yaml#/Friend\n",
        );
        write(
            directory.path(),
            "workspace/schemas/nested.yaml",
            "Friend:\n  type: object\n  properties:\n    name: { type: string }\n",
        );
        let config = resolved_config(directory.path(), "");

        let graph = load_ok(&config);

        assert_eq!(graph.documents().len(), 3);
        assert_eq!(graph.edges().len(), 2);
        let ids = graph
            .source_tuples()
            .into_iter()
            .map(|(id, _)| id)
            .collect::<Vec<_>>();
        assert_eq!(
            ids,
            vec![
                "workspace/entry.yaml",
                "workspace/schemas/nested.yaml",
                "workspace/schemas/pet.yaml",
            ]
        );
        let pet = graph
            .resolve(
                graph.entry().id,
                "./schemas/pet.yaml#/Pet/properties/friend",
            )
            .expect("cross-file node should resolve");
        assert_eq!(pet.value["$ref"], "nested.yaml#/Friend");
    }

    /// Writes an entry declaring `entry` whose one schema is taken from `other.yaml`, written as `other`.
    fn referencing_graph(directory: &Path, entry: &str, other: &str) -> ResolvedConfig {
        write(
            directory,
            "workspace/entry.yaml",
            &format!(
                "openapi: {entry}\ncomponents:\n  schemas:\n    Pet:\n      $ref: ./other.yaml#/components/schemas/Pet\n"
            ),
        );
        write(directory, "workspace/other.yaml", other);
        resolved_config(directory, "")
    }

    #[test]
    fn records_the_line_every_openapi_document_declares() {
        let directory = TempDir::new().expect("tempdir should be created");
        let config = referencing_graph(
            directory.path(),
            "3.2.1",
            "openapi: 3.2.0\ncomponents:\n  schemas:\n    Pet: { type: string }\n",
        );
        let graph = load_ok(&config);
        let versions = graph
            .documents()
            .iter()
            .map(|document| (document.source_id.as_str(), document.oas_version))
            .collect::<Vec<_>>();
        assert_eq!(
            versions,
            [
                ("workspace/entry.yaml", Some(OasVersion::V3_2)),
                ("workspace/other.yaml", Some(OasVersion::V3_2)),
            ]
        );
    }

    #[test]
    fn a_document_without_an_openapi_root_declares_no_line() {
        let directory = TempDir::new().expect("tempdir should be created");
        let config = referencing_graph(
            directory.path(),
            "3.1.0",
            "components:\n  schemas:\n    Pet: { type: string }\n",
        );
        let graph = load_ok(&config);
        let versions = graph
            .documents()
            .iter()
            .map(|document| document.oas_version)
            .collect::<Vec<_>>();
        assert_eq!(versions, [Some(OasVersion::V3_1), None]);
    }

    #[test]
    fn warns_when_a_referenced_document_declares_another_line() {
        for (entry, other, message) in [
            (
                "3.1.0",
                "3.0.3",
                "document declares OpenAPI 3.0 but the entry document declares OpenAPI 3.1; it is interpreted under OpenAPI 3.1",
            ),
            (
                "3.2.0",
                "3.1.1",
                "document declares OpenAPI 3.1 but the entry document declares OpenAPI 3.2; it is interpreted under OpenAPI 3.2",
            ),
        ] {
            let directory = TempDir::new().expect("tempdir should be created");
            let config = referencing_graph(
                directory.path(),
                entry,
                &format!(
                    "openapi: {other}\ncomponents:\n  schemas:\n    Pet: {{ type: string }}\n"
                ),
            );
            let mut sink = DiagnosticSink::new();
            load_graph(&config, &mut InputRecorder::off(), &mut sink).expect("graph should load");
            let reported = sink
                .as_slice()
                .iter()
                .map(|diagnostic| {
                    (
                        diagnostic.code,
                        diagnostic.severity,
                        diagnostic.category,
                        diagnostic.message.as_str(),
                        diagnostic.source_id.as_deref(),
                        diagnostic.json_pointer.as_deref(),
                    )
                })
                .collect::<Vec<_>>();
            assert_eq!(
                reported,
                [(
                    "OASTS2108",
                    Severity::Warning,
                    Category::Input,
                    message,
                    Some("workspace/other.yaml"),
                    Some("/openapi"),
                )]
            );
        }
    }

    #[test]
    fn a_referenced_document_under_an_unsupported_entry_is_not_compared() {
        for (other, expected) in [("3.1.0", Some(OasVersion::V3_1)), ("3.3.0", None)] {
            let directory = TempDir::new().expect("tempdir should be created");
            let config = referencing_graph(
                directory.path(),
                "3.3.0",
                &format!(
                    "openapi: {other}\ncomponents:\n  schemas:\n    Pet: {{ type: string }}\n"
                ),
            );
            let graph = load_ok(&config);
            let versions = graph
                .documents()
                .iter()
                .map(|document| document.oas_version)
                .collect::<Vec<_>>();
            assert_eq!(versions, [None, expected], "{other}");
            // The entry's own version is the error the compile reports.
            let mut sink = DiagnosticSink::new();
            assert!(crate::parse::parse(&graph, &mut sink).is_none());
            let reported = sink
                .as_slice()
                .iter()
                .map(|diagnostic| (diagnostic.code, diagnostic.source_id.as_deref()))
                .collect::<Vec<_>>();
            assert_eq!(
                reported,
                [("OASTS2101", Some("workspace/entry.yaml"))],
                "{other}"
            );
        }
    }

    /// An error raised inside a referenced document while it is admitted keeps the pointer into that document, rather than taking the `$ref` site in the document that referenced it.
    #[test]
    fn an_error_inside_a_referenced_document_points_into_that_document() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    Pet:\n      $ref: ./pet.yaml\n    Other:\n      $ref: ./other.yaml\n",
        );
        write(
            directory.path(),
            "workspace/pet.yaml",
            "$id: https://example.test/pet\ntype: string\n",
        );
        write(
            directory.path(),
            "workspace/other.yaml",
            "$id: https://example.test/pet\ntype: string\n",
        );
        let config = resolved_config(directory.path(), "");
        let diagnostic = assert_load_code(&config, "OASTS2028");
        assert_eq!(
            diagnostic.source_id.as_deref(),
            Some("workspace/other.yaml")
        );
        assert_eq!(diagnostic.json_pointer.as_deref(), Some("/$id"));
    }

    #[test]
    fn rejects_a_referenced_document_with_an_unsupported_line() {
        for (declared, message) in [
            (
                "'3.3.0'",
                "unsupported OpenAPI version '3.3.0'; expected 3.0.x, 3.1.x or 3.2.x",
            ),
            (
                "'3.1'",
                "unsupported OpenAPI version '3.1'; expected 3.0.x, 3.1.x or 3.2.x",
            ),
            (
                "3.1",
                "unsupported OpenAPI version 3.1; expected 3.0.x, 3.1.x or 3.2.x",
            ),
        ] {
            let directory = TempDir::new().expect("tempdir should be created");
            let config = referencing_graph(
                directory.path(),
                "3.1.0",
                &format!(
                    "openapi: {declared}\ncomponents:\n  schemas:\n    Pet: {{ type: string }}\n"
                ),
            );
            let diagnostic = assert_load_code(&config, "OASTS2101");
            assert_eq!(diagnostic.severity, Severity::Error);
            assert_eq!(diagnostic.message, message);
            assert_eq!(
                diagnostic.source_id.as_deref(),
                Some("workspace/other.yaml")
            );
            assert_eq!(diagnostic.json_pointer.as_deref(), Some("/openapi"));
        }
    }

    /// A referenced root whose `openapi` member is itself a schema — a schema map with an entry of that name — is an ordinary schema resource: its `$anchor`s and `$id`s count, and its version is not read.
    #[test]
    fn a_referenced_root_whose_openapi_member_is_a_schema_is_a_schema_resource() {
        for openapi in ["{ type: string }", "true"] {
            let directory = TempDir::new().expect("tempdir should be created");
            write(
                directory.path(),
                "workspace/entry.yaml",
                concat!(
                    "openapi: 3.1.0\n",
                    "components:\n",
                    "  schemas:\n",
                    "    Pet:\n",
                    "      $ref: ./defs.yaml#/Pet\n",
                    "    Tag:\n",
                    "      $ref: ./defs.yaml#tag\n",
                    "    Friend:\n",
                    "      $ref: ./defs.yaml#/$defs/Group/$defs/Friend\n",
                ),
            );
            write(
                directory.path(),
                "workspace/defs.yaml",
                &format!(
                    concat!(
                        "openapi: {}\n",
                        "Pet:\n",
                        "  type: string\n",
                        "$defs:\n",
                        "  Tag:\n",
                        "    $anchor: tag\n",
                        "    type: string\n",
                        "  Group:\n",
                        "    $id: sub/group.yaml\n",
                        "    $defs:\n",
                        "      Friend:\n",
                        "        $ref: friend.yaml\n",
                        "  Node:\n",
                        "    $recursiveRef: '#'\n",
                    ),
                    openapi
                ),
            );
            write(
                directory.path(),
                "workspace/sub/friend.yaml",
                "type: integer\n",
            );
            let config = resolved_config(directory.path(), "");
            let graph = load_ok(&config);
            let defs = graph
                .documents()
                .iter()
                .find(|document| document.source_id == "workspace/defs.yaml")
                .expect("the referenced document is loaded");
            assert_eq!(defs.oas_version, None, "{openapi}");
            assert!(
                graph
                    .documents()
                    .iter()
                    .any(|document| document.source_id == "workspace/sub/friend.yaml"),
                "{openapi}"
            );
            assert_eq!(
                graph
                    .resolve_recursive_ref(defs.id, "/$defs/Node")
                    .expect("the root is a schema"),
                DynamicResolution::Plain,
                "{openapi}"
            );
        }
    }

    /// The entry is meant to be an OpenAPI document, so a non-string `openapi` there does not turn it into a schema: its anchors still register, and the load reaches the parser, which reports the field.
    #[test]
    fn an_entry_whose_openapi_member_is_not_a_string_still_loads_as_an_openapi_document() {
        for openapi in ["{ type: string }", "3.1"] {
            let directory = TempDir::new().expect("tempdir should be created");
            write(
                directory.path(),
                "workspace/entry.yaml",
                &format!(
                    "openapi: {openapi}\ncomponents:\n  schemas:\n    Tag:\n      $anchor: tag\n      type: string\n    Pet:\n      $ref: '#tag'\n"
                ),
            );
            let config = resolved_config(directory.path(), "");
            let graph = load_ok(&config);
            assert_eq!(graph.entry().oas_version, None, "{openapi}");
            assert_eq!(
                graph
                    .resolve_recursive_ref(graph.entry().id, "/components/schemas")
                    .expect("the root is the OpenAPI Object"),
                DynamicResolution::NonSchemaRoot,
                "{openapi}"
            );
            let mut sink = DiagnosticSink::new();
            assert!(crate::parse::parse(&graph, &mut sink).is_none());
            let reported = sink
                .as_slice()
                .iter()
                .map(|diagnostic| {
                    (
                        diagnostic.code,
                        diagnostic.message.as_str(),
                        diagnostic.json_pointer.as_deref(),
                    )
                })
                .collect::<Vec<_>>();
            assert_eq!(
                reported,
                [(
                    "OASTS2101",
                    "entry document is missing a string 'openapi' field",
                    Some("/openapi")
                )],
                "{openapi}"
            );
        }
    }

    /// Loads `config` through `fetcher`, which must fail, and returns the one error it reports.
    fn reported_error(config: &ResolvedConfig, fetcher: FetcherHandle) -> Diagnostic {
        let mut sink = DiagnosticSink::new();
        let graph = load_graph_with_host(
            config,
            SourceHandle::Fs,
            fetcher,
            &mut InputRecorder::off(),
            &mut sink,
        );
        assert!(graph.is_none());
        let errors = sink
            .as_slice()
            .iter()
            .filter(|diagnostic| diagnostic.severity == Severity::Error)
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(errors.len(), 1, "{errors:#?}");
        errors.into_iter().next().expect("one error was reported")
    }

    /// A referenced file that is refused or cannot be obtained is reported at the `$ref` that asked for it, and one whose own bytes are at fault is reported against that file.
    #[test]
    fn a_referenced_file_failure_is_reported_where_it_can_be_fixed() {
        const AT_REF: (&str, Option<&str>) =
            ("workspace/entry.yaml", Some("/components/schemas/Pet/$ref"));
        let oversized = format!("Pet: {{ type: string }}\n# {}\n", "x".repeat(1_100));
        for (reference, pet, limits, code, (source, pointer)) in [
            (
                "https://cdn.example/pet.yaml",
                None,
                "",
                "OASTS2021",
                AT_REF,
            ),
            ("./missing.yaml", None, "", "OASTS1003", AT_REF),
            ("../outside.yaml", None, "", "OASTS2001", AT_REF),
            (
                "./pet.yaml#/Pet",
                Some("Pet: { type: string }\n"),
                "limits:\n  maxDocuments: 1\n",
                "OASTS2013",
                AT_REF,
            ),
            (
                "./pet.yaml#/Pet",
                Some(oversized.as_str()),
                "limits:\n  maxTotalBytes: 1024\n",
                "OASTS2012",
                AT_REF,
            ),
            (
                "./pet.yaml#/Pet",
                Some(oversized.as_str()),
                "limits:\n  maxDocumentBytes: 1024\n",
                "OASTS2011",
                ("workspace/pet.yaml", None),
            ),
            (
                "./pet.yaml#/Pet",
                Some("Pet: [\n"),
                "",
                "OASTS2003",
                ("workspace/pet.yaml", None),
            ),
            (
                "./pet.yaml#/Pet",
                Some("openapi: 3.3.0\nPet: { type: string }\n"),
                "",
                "OASTS2101",
                ("workspace/pet.yaml", Some("/openapi")),
            ),
        ] {
            let directory = TempDir::new().expect("tempdir should be created");
            write(
                directory.path(),
                "workspace/entry.yaml",
                &format!(
                    "openapi: 3.1.0\ncomponents:\n  schemas:\n    Pet:\n      $ref: {reference}\n"
                ),
            );
            write(directory.path(), "outside.yaml", "Pet: { type: string }\n");
            if let Some(pet) = pet {
                write(directory.path(), "workspace/pet.yaml", pet);
            }
            let config = resolved_config(directory.path(), limits);
            let diagnostic = reported_error(&config, FetcherHandle::None);
            assert_eq!(
                (
                    diagnostic.code,
                    diagnostic.source_id.as_deref(),
                    diagnostic.json_pointer.as_deref()
                ),
                (code, Some(source), pointer),
                "{reference} {limits}"
            );
        }
    }

    /// The `$ref` a failure is reported at is the one in the document that wrote it, not the entry's.
    #[test]
    fn a_failure_past_the_first_reference_is_reported_at_the_reference_that_reached_it() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    Pet:\n      $ref: ./pet.yaml#/Pet\n",
        );
        write(
            directory.path(),
            "workspace/pet.yaml",
            "Pet:\n  properties:\n    owner:\n      $ref: ./missing.yaml\n",
        );
        let config = resolved_config(directory.path(), "");
        let diagnostic = reported_error(&config, FetcherHandle::None);
        assert_eq!(
            (
                diagnostic.code,
                diagnostic.source_id.as_deref(),
                diagnostic.json_pointer.as_deref()
            ),
            (
                "OASTS1003",
                Some("workspace/pet.yaml"),
                Some("/Pet/properties/owner/$ref")
            )
        );
    }

    #[test]
    fn graph_resolve_reuses_the_loaded_document_for_fragment_only_references() {
        let directory = TempDir::new().expect("tempdir should be created");
        let entry = write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    Pet: { type: string }\n",
        );
        let config = resolved_config(directory.path(), "");
        let graph = load_ok(&config);
        fs::remove_file(entry).expect("loaded document should be removable");

        let pet = graph
            .resolve(graph.entry().id, "#/components/schemas/Pet")
            .expect("fragment-only reference should reuse the loaded document");

        assert_eq!(pet.value["type"], "string");
    }

    #[test]
    fn input_yaml_resolves_anchors_aliases_and_merge_keys() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            concat!(
                "openapi: 3.1.0\n",
                "components:\n",
                "  parameters:\n",
                "    Common: &common\n",
                "      name: id\n",
                "      in: query\n",
                "      schema: { type: string }\n",
                "paths:\n",
                "  /pets:\n",
                "    parameters:\n",
                "      - *common\n",
                "    get:\n",
                "      parameters:\n",
                "        - name: id\n",
                "          in: query\n",
                "          schema: { type: string }\n",
                "      responses: {}\n",
                "x-first: &first [*common]\n",
                "x-second: &second [*first]\n",
                "x-third: *second\n",
                "x-merge:\n",
                "  <<: *common\n",
            ),
        );
        let config = resolved_config(directory.path(), "");

        let graph = load_ok(&config);
        let document = &graph.entry().value;

        assert_eq!(
            document["paths"]["/pets"]["parameters"][0],
            document["paths"]["/pets"]["get"]["parameters"][0]
        );
        assert_eq!(document["x-third"], document["x-second"]);
        assert_eq!(document["x-second"][0], document["x-first"]);
        assert_eq!(
            document["x-merge"],
            document["components"]["parameters"]["Common"]
        );
    }

    #[test]
    fn input_yaml_alias_expansion_has_a_named_node_budget() {
        let directory = TempDir::new().expect("tempdir should be created");
        let mut document = String::from("openapi: 3.1.0\npaths: {}\nx0: &a0 leaf\n");
        for level in 1..=13 {
            document.push_str(&format!(
                "x{level}: &a{level} [*a{}, *a{}, *a{}]\n",
                level - 1,
                level - 1,
                level - 1
            ));
        }
        write(directory.path(), "workspace/entry.yaml", &document);
        let config = resolved_config(directory.path(), "");

        let diagnostic = assert_load_code(&config, CODE_DOCUMENT_PARSE);

        assert!(diagnostic.message.contains("alias expansion"));
        assert!(diagnostic.message.contains("1000000"));
    }

    #[test]
    fn allow_paths_use_config_index_and_longest_containing_root() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    Pet:\n      $ref: ../allowed/deep/pet.yaml#/Pet\n    Other:\n      $ref: ../allowed/other.yaml#/Other\n",
        );
        write(
            directory.path(),
            "allowed/deep/pet.yaml",
            "Pet: { type: string }\n",
        );
        write(
            directory.path(),
            "allowed/other.yaml",
            "Other: { type: number }\n",
        );
        let config = resolved_config(
            directory.path(),
            "local:\n  allowPaths: [allowed, allowed/deep]\n",
        );

        let graph = load_ok(&config);
        let ids = graph
            .source_tuples()
            .into_iter()
            .map(|(id, _)| id)
            .collect::<Vec<_>>();

        assert!(ids.contains(&"allow/0/other.yaml".to_owned()));
        assert!(ids.contains(&"allow/1/pet.yaml".to_owned()));
    }

    #[test]
    fn reference_outside_every_authorized_root_is_rejected() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    Pet:\n      $ref: ../outside/pet.yaml#/Pet\n",
        );
        write(
            directory.path(),
            "outside/pet.yaml",
            "Pet: { type: string }\n",
        );
        let config = resolved_config(directory.path(), "");

        let diagnostic = assert_load_code(&config, CODE_REF_ESCAPE);
        assert!(diagnostic.message.contains("escapes workspaceRoot"));
    }

    #[cfg(unix)]
    #[test]
    fn symlink_inside_workspace_pointing_outside_is_rejected() {
        use std::os::unix::fs::symlink;

        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    Pet:\n      $ref: escape/pet.yaml#/Pet\n",
        );
        write(
            directory.path(),
            "outside/pet.yaml",
            "Pet: { type: string }\n",
        );
        symlink(
            directory.path().join("outside"),
            directory.path().join("workspace/escape"),
        )
        .expect("fixture symlink should be created");
        let config = resolved_config(directory.path(), "");

        assert_load_code(&config, CODE_REF_ESCAPE);
    }

    #[test]
    fn a_retrievable_reference_is_refused_when_the_config_authorizes_no_host() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    Pet:\n      $ref: https://example.invalid/pet.yaml#/Pet\n",
        );
        let config = resolved_config(directory.path(), "");

        let diagnostic = assert_load_code(&config, CODE_REMOTE_UNAUTHORIZED);
        assert!(
            diagnostic
                .message
                .contains("'example.invalid' is not listed in remote.allowHosts"),
            "{}",
            diagnostic.message
        );
    }

    #[test]
    fn a_retrievable_entry_reaches_the_loader_and_is_refused_there() {
        let directory = TempDir::new().expect("tempdir should be created");
        let config_path = write(
            directory.path(),
            "oasts.yaml",
            "schemaVersion: 1\ninput: { url: https://example.invalid/openapi.yaml }\noutput: generated\n",
        );
        let config = load_single(Some(&config_path), directory.path())
            .expect("remote input should reach the loader");

        assert_load_code(&config, CODE_REMOTE_UNAUTHORIZED);
    }

    #[test]
    fn logical_id_encoding_is_segment_based_and_does_not_normalize_unicode() {
        assert_eq!(
            encode_relative_path(Path::new("%2F")),
            Ok("%252F".to_owned())
        );
        assert_eq!(encode_relative_path(Path::new("a/b")), Ok("a/b".to_owned()));
        assert_eq!(encode_relative_path(Path::new("%")), Ok("%25".to_owned()));
        assert_eq!(
            encode_relative_path(Path::new("a b")),
            Ok("a%20b".to_owned())
        );
        assert_eq!(encode_relative_path(Path::new("#")), Ok("%23".to_owned()));
        let composed = encode_relative_path(Path::new("é")).expect("path should encode");
        let decomposed = encode_relative_path(Path::new("e\u{301}")).expect("path should encode");
        assert_eq!(composed, "%C3%A9");
        assert_eq!(decomposed, "e%CC%81");
        assert_ne!(composed, decomposed);
    }

    #[cfg(unix)]
    #[test]
    fn non_unicode_canonical_path_is_a_named_input_diagnostic() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let directory = TempDir::new().expect("tempdir should be created");
        write(directory.path(), "workspace/entry.yaml", "openapi: 3.1.0\n");
        let mut config = resolved_config(directory.path(), "");
        let invalid_name = OsString::from_vec(vec![b'n', b'o', b'n', 0xff]);
        let invalid_path = directory.path().join("workspace").join(invalid_name);
        fs::write(&invalid_path, "openapi: 3.1.0\n")
            .expect("non-Unicode fixture should be written");
        config.input = invalid_path;

        assert_load_code(&config, CODE_NON_UNICODE_PATH);
    }

    #[test]
    fn logical_ids_are_stable_across_checkout_relocation() {
        fn fixture(root: &Path) -> Vec<(String, [u8; 32])> {
            write(
                root,
                "workspace/entry.yaml",
                "openapi: 3.1.0\ncomponents:\n  schemas:\n    Pet:\n      $ref: schemas/pet.yaml#/Pet\n",
            );
            write(
                root,
                "workspace/schemas/pet.yaml",
                "Pet: { type: string }\n",
            );
            let config = resolved_config(root, "");
            load_ok(&config).source_tuples()
        }

        let first = TempDir::new().expect("first tempdir should be created");
        let second = TempDir::new().expect("second tempdir should be created");
        let first_tuples = fixture(first.path());
        let second_tuples = fixture(second.path());

        assert_eq!(first_tuples, second_tuples);
        for (id, _) in first_tuples {
            assert!(!id.contains(first.path().to_string_lossy().as_ref()));
            assert!(!id.contains(second.path().to_string_lossy().as_ref()));
        }
    }

    #[test]
    fn json_pointer_unescapes_tilde_and_slash_tokens() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    'a/b':\n      type: object\n      properties:\n        '~key': { type: string }\n    Holder:\n      $ref: '#/components/schemas/a~1b/properties/~0key'\n",
        );
        let config = resolved_config(directory.path(), "");
        let graph = load_ok(&config);

        let node = graph
            .resolve(
                graph.entry().id,
                "#/components/schemas/a~1b/properties/~0key",
            )
            .expect("escaped pointer should resolve");
        assert_eq!(node.value["type"], "string");
    }

    #[test]
    fn missing_json_pointer_target_is_an_input_diagnostic() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    Pet:\n      $ref: '#/components/schemas/Missing'\n",
        );
        let config = resolved_config(directory.path(), "");

        assert_load_code(&config, CODE_POINTER);
    }

    #[test]
    fn max_ref_depth_names_limit_and_offending_document() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    A:\n      $ref: a.yaml#/A\n",
        );
        write(
            directory.path(),
            "workspace/a.yaml",
            "A:\n  $ref: b.yaml#/B\n",
        );
        write(
            directory.path(),
            "workspace/b.yaml",
            "B: { type: string }\n",
        );
        let config = resolved_config(directory.path(), "limits:\n  maxRefDepth: 1\n");

        let diagnostic = assert_load_code(&config, CODE_MAX_REF_DEPTH);
        assert!(diagnostic.message.contains("maxRefDepth"));
        assert_eq!(diagnostic.source_id.as_deref(), Some("workspace/b.yaml"));
    }

    #[test]
    fn max_document_bytes_is_enforced() {
        let directory = TempDir::new().expect("tempdir should be created");
        let entry = format!("openapi: 3.1.0\n# {}\n", "x".repeat(1_100));
        write(directory.path(), "workspace/entry.yaml", &entry);
        let config = resolved_config(directory.path(), "limits:\n  maxDocumentBytes: 1024\n");

        assert_load_code(&config, CODE_MAX_DOCUMENT_BYTES);
    }

    #[test]
    fn max_documents_is_enforced() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    Pet:\n      $ref: pet.yaml#/Pet\n",
        );
        write(
            directory.path(),
            "workspace/pet.yaml",
            "Pet: { type: string }\n",
        );
        let config = resolved_config(directory.path(), "limits:\n  maxDocuments: 1\n");

        assert_load_code(&config, CODE_MAX_DOCUMENTS);
    }

    #[test]
    fn max_total_bytes_is_enforced() {
        let directory = TempDir::new().expect("tempdir should be created");
        let entry = format!(
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    Pet:\n      $ref: pet.yaml#/Pet\n# {}\n",
            "e".repeat(520)
        );
        let pet = format!("Pet: {{ type: string }}\n# {}\n", "p".repeat(520));
        write(directory.path(), "workspace/entry.yaml", &entry);
        write(directory.path(), "workspace/pet.yaml", &pet);
        let config = resolved_config(directory.path(), "limits:\n  maxTotalBytes: 1024\n");

        assert_load_code(&config, CODE_MAX_TOTAL_BYTES);
    }

    #[test]
    fn schema_position_cycle_is_legal_and_retained_as_an_edge() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    Pet:\n      type: object\n      properties:\n        children:\n          type: array\n          items:\n            $ref: '#/components/schemas/Pet'\n",
        );
        let config = resolved_config(directory.path(), "");

        let graph = load_ok(&config);
        assert_eq!(graph.edges().len(), 1);
        assert_eq!(graph.edges()[0].position, PositionKind::Schema);
    }

    #[test]
    fn cycle_through_non_schema_position_is_rejected() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\ncomponents:\n  responses:\n    A:\n      $ref: '#/components/responses/B'\n    B:\n      $ref: '#/components/responses/A'\n",
        );
        let config = resolved_config(directory.path(), "");

        assert_load_code(&config, CODE_NON_SCHEMA_CYCLE);
    }

    #[test]
    fn schema_id_changes_the_base_for_nested_relative_refs() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    Holder:\n      $id: ./sub/x.yaml\n      type: object\n      properties:\n        pet:\n          $ref: pet.yaml#/Pet\n",
        );
        write(
            directory.path(),
            "workspace/sub/pet.yaml",
            "Pet: { type: string }\n",
        );
        let config = resolved_config(directory.path(), "");

        let graph = load_ok(&config);
        assert!(
            graph
                .source_tuples()
                .iter()
                .any(|(id, _)| id == "workspace/sub/pet.yaml")
        );
    }

    #[test]
    fn same_file_forward_anchor_reference_resolves() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    Forward:\n      $ref: '#Foo'\n    Target:\n      $anchor: Foo\n      type: string\n",
        );
        let config = resolved_config(directory.path(), "");

        let graph = load_ok(&config);

        assert_eq!(graph.edges().len(), 1);
        assert_eq!(
            graph.edges()[0].to.json_pointer,
            "/components/schemas/Target"
        );
        let target = graph
            .resolve(graph.entry().id, "#Foo")
            .expect("plain-name anchor should resolve");
        assert_eq!(target.value["type"], "string");
        assert_eq!(
            graph
                .resolve(graph.entry().id, "#%")
                .expect_err("invalid percent escape should fail")
                .code,
            CODE_INVALID_REFERENCE
        );
    }

    #[test]
    fn unicode_escaped_dollar_anchor_key_still_registers() {
        // The raw file bytes spell the `$anchor` key with the dollar as the JSON `$` unicode
        // escape, so the fast-reject must fire on that spelling or the anchor never registers and
        // `#Foo` fails to resolve. Build the escape from bytes so this test source carries no
        // backslash that a JSON-escaping toolchain could collapse back into a literal `$`.
        let escaped_dollar_bytes = [0x5C, 0x75, 0x30, 0x30, 0x32, 0x34u8];
        let escaped_dollar = std::str::from_utf8(&escaped_dollar_bytes)
            .expect("ascii unicode escape is valid utf-8");
        let content = [
            r##"{"openapi":"3.1.0","components":{"schemas":{"Forward":{"$ref":"#Foo"},"Target":{""##,
            escaped_dollar,
            r##"anchor":"Foo","type":"string"}}}}"##,
        ]
        .concat();

        let directory = TempDir::new().expect("tempdir should be created");
        write(directory.path(), "workspace/entry.json", &content);
        let config = resolved_json_config(directory.path());

        let graph = load_ok(&config);
        let target = graph
            .resolve(graph.entry().id, "#Foo")
            .expect("escaped-dollar anchor should register and resolve");
        assert_eq!(target.value["type"], "string");
    }

    #[test]
    fn anchor_resolution_uses_the_innermost_schema_id_scope() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    RootTarget:\n      $anchor: Foo\n      type: string\n    Inner:\n      $id: ./inner.json\n      $defs:\n        InnerTarget:\n          $anchor: Foo\n          type: number\n        Reference:\n          $ref: '#Foo'\n",
        );
        let config = resolved_config(directory.path(), "");

        let graph = load_ok(&config);

        let edge = graph
            .edges()
            .iter()
            .find(|edge| edge.reference == "#Foo")
            .expect("inner reference edge");
        assert_eq!(
            edge.to.json_pointer,
            "/components/schemas/Inner/$defs/InnerTarget"
        );
        let root_target = graph
            .resolve(graph.entry().id, "#Foo")
            .expect("root anchor should resolve");
        assert_eq!(root_target.value["type"], "string");
        let inner_target = graph
            .resolve(graph.entry().id, "./inner.json#Foo")
            .expect("inner resource anchor should resolve");
        assert_eq!(inner_target.value["type"], "number");
    }

    #[test]
    fn cross_file_anchor_reference_resolves() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    External:\n      $ref: './b.yaml#Foo'\n",
        );
        write(
            directory.path(),
            "workspace/b.yaml",
            "$anchor: Foo\ntype: boolean\n",
        );
        let config = resolved_config(directory.path(), "");

        let graph = load_ok(&config);

        assert_eq!(graph.edges().len(), 1);
        assert_eq!(graph.edges()[0].to.doc_id, DocId(1));
        assert_eq!(graph.edges()[0].to.json_pointer, "");
        let target = graph
            .resolve(graph.entry().id, "./b.yaml#Foo")
            .expect("cross-file anchor should resolve");
        assert_eq!(target.value["type"], "boolean");
    }

    #[test]
    fn dynamic_reference_resolution_distinguishes_pinned_plain_and_path_dependent_targets() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    Plain:\n      $anchor: Ordinary\n      type: string\n    Pinned:\n      $id: https://example.invalid/pinned\n      $dynamicAnchor: Only\n      $defs:\n        Reference:\n          $dynamicRef: '#Only'\n    First:\n      $id: https://example.invalid/first\n      $dynamicAnchor: Shared\n      $defs:\n        Reference:\n          $dynamicRef: '#Shared'\n    Second:\n      $id: https://example.invalid/second\n      $dynamicAnchor: Shared\n      type: number\n",
        );
        let config = resolved_config(directory.path(), "");
        let graph = load_ok(&config);
        let entry = graph.entry().id;

        assert_eq!(
            graph
                .resolve_dynamic_ref(entry, "/components/schemas/Plain", "#Ordinary")
                .expect("plain anchor should resolve like $ref"),
            DynamicResolution::Plain
        );
        assert_eq!(
            graph
                .resolve_dynamic_ref(
                    entry,
                    "/components/schemas/Plain",
                    "#/components/schemas/Pinned",
                )
                .expect("pointer fragment should resolve like $ref"),
            DynamicResolution::Plain
        );
        assert_eq!(
            graph
                .resolve_dynamic_ref(
                    entry,
                    "/components/schemas/Plain",
                    "https://example.invalid/pinned",
                )
                .expect("fragmentless reference should resolve like $ref"),
            DynamicResolution::Plain
        );
        assert_eq!(
            graph
                .resolve_dynamic_ref(entry, "/components/schemas/Pinned/$defs/Reference", "#Only",)
                .expect("one declaring resource pins the target"),
            DynamicResolution::Pinned(NodeLocation {
                doc_id: entry,
                json_pointer: "/components/schemas/Pinned".to_owned(),
            })
        );
        assert_eq!(
            graph
                .resolve_dynamic_ref(
                    entry,
                    "/components/schemas/First/$defs/Reference",
                    "#Shared",
                )
                .expect("two declaring resources defer the target"),
            DynamicResolution::PathDependent {
                declaring_resources: 2,
            }
        );
        assert_eq!(
            graph
                .resolve_dynamic_ref(entry, "/components/schemas/Pinned/$defs/Reference", "#%",)
                .expect_err("invalid percent escape should fail")
                .code,
            CODE_INVALID_REFERENCE
        );
    }

    #[test]
    fn recursive_reference_resolution_distinguishes_all_resource_shapes() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    First:\n      $id: https://example.invalid/first\n      $recursiveAnchor: true\n      $defs:\n        Reference:\n          $recursiveRef: '#'\n    Second:\n      $id: https://example.invalid/second\n      $recursiveAnchor: true\n    Disabled:\n      $id: https://example.invalid/disabled\n      $recursiveAnchor: false\n      $defs:\n        Reference: {}\n",
        );
        let config = resolved_config(directory.path(), "");
        let graph = load_ok(&config);
        let entry = graph.entry().id;

        assert_eq!(
            graph
                .resolve_recursive_ref(entry, "/components/schemas/First/$defs/Reference")
                .expect("two recursive resources defer the target"),
            DynamicResolution::PathDependent {
                declaring_resources: 2,
            }
        );
        assert_eq!(
            graph
                .resolve_recursive_ref(entry, "/components/schemas/Disabled/$defs/Reference")
                .expect("false recursive anchor behaves like $ref"),
            DynamicResolution::Plain
        );
        assert_eq!(
            graph
                .resolve_recursive_ref(entry, "/components/schemas")
                .expect("OpenAPI root is not a schema resource"),
            DynamicResolution::NonSchemaRoot
        );

        let schema_directory = TempDir::new().expect("tempdir should be created");
        write(
            schema_directory.path(),
            "workspace/entry.yaml",
            "$recursiveAnchor: true\n$recursiveRef: '#'\n",
        );
        let schema_config = resolved_config(schema_directory.path(), "");
        let schema_graph = load_ok(&schema_config);
        assert_eq!(
            schema_graph
                .resolve_recursive_ref(schema_graph.entry().id, "")
                .expect("standalone schema root should pin"),
            DynamicResolution::Pinned(NodeLocation {
                doc_id: schema_graph.entry().id,
                json_pointer: String::new(),
            })
        );
    }

    #[test]
    fn dynamic_identifier_shapes_and_duplicates_are_rejected() {
        for schema in [
            "Invalid:\n      $dynamicAnchor: 9bad\n",
            "Invalid:\n      $dynamicAnchor: 7\n",
            "First:\n      $dynamicAnchor: Same\n    Second:\n      $dynamicAnchor: Same\n",
            "Invalid:\n      $recursiveAnchor: yes\n",
        ] {
            let directory = TempDir::new().expect("tempdir should be created");
            write(
                directory.path(),
                "workspace/entry.yaml",
                &format!("openapi: 3.1.0\ncomponents:\n  schemas:\n    {schema}"),
            );
            let config = resolved_config(directory.path(), "");

            assert_load_code(&config, CODE_INVALID_REFERENCE);
        }
    }

    #[test]
    fn absolute_id_resolves_to_registered_resource_without_fetching() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    Target:\n      $id: https://example.invalid/target\n      type: string\n    Holder:\n      $ref: https://example.invalid/target\n",
        );
        let config = resolved_config(directory.path(), "");

        let graph = load_ok(&config);

        assert_eq!(graph.documents().len(), 1);
        assert_eq!(graph.edges().len(), 1);
        assert_eq!(
            graph.edges()[0].to.json_pointer,
            "/components/schemas/Target"
        );
        let target = graph
            .resolve_from(
                graph.entry().id,
                "/components/schemas/Holder",
                "https://example.invalid/target",
            )
            .expect("registered absolute identity should resolve in-document");
        assert_eq!(target.value["type"], "string");
    }

    #[test]
    fn dynamic_resolution_propagates_invalid_base_pointer_and_uri_errors() {
        let directory = TempDir::new().expect("tempdir should be created");
        // The `$id` matters: it registers a schema resource, which is what makes the base-URI walk
        // run at all. A document declaring none takes the fast path that answers with the
        // document's own URI without walking, so there is no pointer there to be invalid.
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    Plain: { $id: 'plain', type: string }\n",
        );
        let config = resolved_config(directory.path(), "");
        let graph = load_ok(&config);
        let entry = graph.entry().id;

        assert_eq!(
            graph
                .resolve_from(entry, "/components/schemas/Plain", "http://[")
                .expect_err("invalid URI should fail")
                .code,
            CODE_INVALID_REFERENCE
        );
        assert_eq!(
            graph
                .resolve_dynamic_ref(entry, "/components/schemas/Missing", "#Node")
                .expect_err("invalid dynamic reference location should fail")
                .code,
            CODE_POINTER
        );
        assert_eq!(
            graph
                .resolve_recursive_ref(entry, "/components/schemas/Missing")
                .expect_err("invalid recursive reference location should fail")
                .code,
            CODE_POINTER
        );
    }

    #[test]
    fn registered_resource_rejects_an_invalid_pointer_fragment() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    Target:\n      $id: https://example.invalid/target\n      type: string\n    Holder:\n      $ref: https://example.invalid/target#/%\n",
        );
        let config = resolved_config(directory.path(), "");

        assert_load_code(&config, CODE_INVALID_REFERENCE);
    }

    #[test]
    fn invalid_anchor_name_is_fatal() {
        for anchor in ["9bad", "7"] {
            let directory = TempDir::new().expect("tempdir should be created");
            write(
                directory.path(),
                "workspace/entry.yaml",
                &format!(
                    "openapi: 3.1.0\ncomponents:\n  schemas:\n    Invalid:\n      $anchor: {anchor}\n      type: string\n"
                ),
            );
            let config = resolved_config(directory.path(), "");

            assert_load_code(&config, CODE_INVALID_REFERENCE);
        }
    }

    #[test]
    fn duplicate_anchor_in_one_resource_is_fatal() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    First:\n      $anchor: Same\n      type: string\n    Second:\n      $anchor: Same\n      type: number\n",
        );
        let config = resolved_config(directory.path(), "");

        assert_load_code(&config, CODE_INVALID_REFERENCE);
    }

    #[test]
    fn unknown_anchor_name_is_fatal() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    Missing:\n      $ref: '#Unknown'\n",
        );
        let config = resolved_config(directory.path(), "");

        let diagnostic = assert_load_code(&config, CODE_INVALID_REFERENCE);
        assert_eq!(
            diagnostic.message,
            "no $anchor 'Unknown' in the target resource"
        );
    }

    #[test]
    fn invalid_percent_escape_in_anchor_reference_is_fatal() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    Target:\n      $anchor: Known\n      type: string\n    Invalid:\n      $ref: '#%'\n",
        );
        let config = resolved_config(directory.path(), "");

        assert_load_code(&config, CODE_INVALID_REFERENCE);
    }

    #[test]
    fn document_without_anchor_text_loads_successfully() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    Plain: { type: string }\n",
        );
        let config = resolved_config(directory.path(), "");

        let graph = load_ok(&config);

        assert_eq!(graph.documents().len(), 1);
    }

    #[test]
    fn anchor_collection_skips_invalid_id_subtrees_and_walks_schema_arrays() {
        let directory = TempDir::new().expect("tempdir should be created");
        let base = file_url(&directory.path().join("entry.yaml")).expect("file URL");
        let value = json!({
            "$anchor": "_Root.good-name",
            "allOf": [
                { "$anchor": "ArrayTarget", "type": "string" },
                { "$id": 7, "$anchor": 5 },
                { "$id": "https://example.invalid/schema", "$anchor": "Remote" }
            ]
        });
        let mut identifiers = IdentifierRegistry::default();
        let pins = BTreeMap::new();

        collect_anchors(
            &value,
            base.clone(),
            unpinned_scan("entry.yaml", &pins),
            &mut identifiers,
        )
        .expect("invalid IDs should stop only their subtrees");

        assert_eq!(identifiers.anchors.len(), 3);
        // An absolute `$id` names a schema resource; it is not a request to fetch one. The anchor
        // beneath it registers against that resource URI rather than the enclosing document's.
        assert_eq!(
            identifiers
                .anchors
                .get(&(
                    "https://example.invalid/schema".to_owned(),
                    "Remote".to_owned()
                ))
                .expect("absolute-$id anchor"),
            &NodeLocation {
                doc_id: DocId(4),
                json_pointer: "/allOf/2".to_owned(),
            }
        );
        assert_eq!(
            identifiers
                .resources
                .get("https://example.invalid/schema")
                .expect("absolute-$id resource"),
            &NodeLocation {
                doc_id: DocId(4),
                json_pointer: "/allOf/2".to_owned(),
            }
        );
        assert_eq!(
            identifiers
                .anchors
                .get(&(resource_base_uri(&base), "ArrayTarget".to_owned()))
                .expect("array anchor"),
            &NodeLocation {
                doc_id: DocId(4),
                json_pointer: "/allOf/0".to_owned(),
            }
        );
        collect_anchors_at(
            &json!({ "$anchor": 5 }),
            "",
            WalkContext::Skip,
            base.clone(),
            unpinned_scan("entry.yaml", &pins),
            &mut identifiers,
        )
        .expect("skipped contexts are ignored");
        collect_anchors_at(
            &json!([]),
            "",
            WalkContext::SchemaMap,
            base.clone(),
            unpinned_scan("entry.yaml", &pins),
            &mut identifiers,
        )
        .expect("schema-map arrays are ignored");
        assert_eq!(
            collect_anchors_at(
                &json!({ "$anchor": 5 }),
                "",
                WalkContext::Schema,
                base,
                unpinned_scan("entry.yaml", &pins),
                &mut identifiers,
            )
            .expect_err("non-string anchor should fail")
            .code,
            CODE_INVALID_REFERENCE
        );
        assert_eq!(
            collect_anchors(
                &json!({ "allOf": [{ "$anchor": "9bad" }] }),
                file_url(&directory.path().join("invalid.yaml")).expect("file URL"),
                unpinned_scan("invalid.yaml", &pins),
                &mut identifiers,
            )
            .expect_err("array child errors should propagate")
            .code,
            CODE_INVALID_REFERENCE
        );

        let no_fragment = Url::parse("file:///entry.yaml").expect("URL");
        assert_eq!(
            registered_anchor_location(&no_fragment, &identifiers.anchors, None, None)
                .expect("lookup should succeed"),
            None
        );
        let pointer_fragment = Url::parse("file:///entry.yaml#/%").expect("URL");
        assert_eq!(
            registered_anchor_location(&pointer_fragment, &identifiers.anchors, None, None)
                .expect("lookup should succeed"),
            None
        );
        let encoded_pointer = Url::parse("file:///entry.yaml#%2Ftarget").expect("URL");
        assert_eq!(
            registered_anchor_location(&encoded_pointer, &identifiers.anchors, None, None)
                .expect("lookup should succeed"),
            None
        );
        assert_eq!(
            pointer_or_anchor(&encoded_pointer, DocId(4), &identifiers.anchors, None, None)
                .expect("encoded pointer should resolve"),
            NodeLocation {
                doc_id: DocId(4),
                json_pointer: "/target".to_owned(),
            }
        );
        let invalid_percent = Url::parse("file:///entry.yaml#%").expect("URL");
        assert_eq!(
            pointer_or_anchor(&invalid_percent, DocId(4), &identifiers.anchors, None, None)
                .expect_err("invalid percent escape should fail")
                .code,
            CODE_INVALID_REFERENCE
        );
        let invalid_pointer = Url::parse("file:///entry.yaml#%2Fbad~2escape").expect("URL");
        assert_eq!(
            pointer_or_anchor(&invalid_pointer, DocId(4), &identifiers.anchors, None, None)
                .expect_err("invalid decoded pointer should fail")
                .code,
            CODE_INVALID_REFERENCE
        );
    }

    #[test]
    fn ancestor_schema_id_applies_when_a_cross_file_ref_targets_a_fragment() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    Child:\n      $ref: defs.yaml#/$defs/Child\n",
        );
        write(
            directory.path(),
            "workspace/defs.yaml",
            "$id: ./sub/root.yaml\n$defs:\n  Child:\n    type: object\n    properties:\n      pet:\n        $ref: pet.yaml#/Pet\n",
        );
        write(
            directory.path(),
            "workspace/sub/pet.yaml",
            "Pet: { type: string }\n",
        );
        let config = resolved_config(directory.path(), "");

        let graph = load_ok(&config);
        assert!(
            graph
                .source_tuples()
                .iter()
                .any(|(id, _)| id == "workspace/sub/pet.yaml")
        );
    }

    #[test]
    fn graph_resolve_reports_invalid_ids_paths_and_pointers() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    Pet: { type: string }\n",
        );
        let config = resolved_config(directory.path(), "");
        let graph = load_ok(&config);

        assert_eq!(DocId(7).index(), 7);
        assert_eq!(
            graph.resolve(DocId(99), "#").expect_err("unknown ID").code,
            CODE_INVALID_REFERENCE
        );
        assert_eq!(
            graph
                .resolve(graph.entry().id, "missing.yaml")
                .expect_err("missing file")
                .code,
            CODE_DOCUMENT_IO
        );

        write(directory.path(), "workspace/unloaded.yaml", "value: true\n");
        assert_eq!(
            graph
                .resolve(graph.entry().id, "unloaded.yaml")
                .expect_err("unloaded file")
                .code,
            CODE_DOCUMENT_IO
        );
        write(directory.path(), "outside.yaml", "value: true\n");
        assert_eq!(
            graph
                .resolve(graph.entry().id, "../outside.yaml")
                .expect_err("escaped file")
                .code,
            CODE_REF_ESCAPE
        );
        for (reference, code) in [
            // Nothing loads during resolution, so a URI no document in the graph was retrieved
            // from is a missing target rather than a retrieval that could still be attempted.
            ("https://example.invalid/schema.yaml", CODE_DOCUMENT_IO),
            ("urn:example:schema", CODE_INVALID_REFERENCE),
            ("#/%", CODE_INVALID_REFERENCE),
            ("#not-a-pointer", CODE_INVALID_REFERENCE),
            ("#/missing", CODE_POINTER),
        ] {
            assert_eq!(
                graph
                    .resolve(graph.entry().id, reference)
                    .expect_err("invalid resolution")
                    .code,
                code
            );
        }
    }

    #[test]
    fn builder_reports_workspace_allow_root_entry_and_parse_io_errors() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(directory.path(), "workspace/entry.yaml", "openapi: 3.1.0\n");
        let mut config = resolved_config(directory.path(), "");

        config.workspace_root = directory.path().join("missing-workspace");
        let mut sink = DiagnosticSink::new();
        assert!(load_graph(&config, &mut InputRecorder::off(), &mut sink).is_none());
        assert_eq!(sink.as_slice()[0].code, CODE_DOCUMENT_IO);

        config = resolved_config(directory.path(), "");
        config.local_allow_paths = vec![directory.path().join("missing-allow-root")];
        let mut sink = DiagnosticSink::new();
        assert!(load_graph(&config, &mut InputRecorder::off(), &mut sink).is_none());
        assert_eq!(sink.as_slice()[0].code, CODE_DOCUMENT_IO);

        config = resolved_config(directory.path(), "");
        config.input = directory.path().join("workspace/missing.yaml");
        let mut sink = DiagnosticSink::new();
        assert!(load_graph(&config, &mut InputRecorder::off(), &mut sink).is_none());
        assert_eq!(sink.as_slice()[0].code, CODE_DOCUMENT_IO);

        for (name, contents) in [
            ("bad.json", "{"),
            ("bad.yaml", "value: ["),
            ("bad.unknown", "{ nope: ["),
        ] {
            config = resolved_config(directory.path(), "");
            config.input = write(directory.path(), &format!("workspace/{name}"), contents);
            assert_load_code(&config, CODE_DOCUMENT_PARSE);
        }

        let error = document_byte_len(
            &SourceHandle::Fs,
            &directory.path().join("workspace/missing-metadata.yaml"),
            "workspace/missing-metadata.yaml",
        )
        .expect_err("missing metadata should be an I/O diagnostic");
        assert_eq!(error.code, CODE_DOCUMENT_IO);
        assert!(error.message.contains("failed to read document metadata"));
        assert_eq!(
            error.source_id.as_deref(),
            Some("workspace/missing-metadata.yaml")
        );
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_document_is_an_io_diagnostic() {
        use std::os::unix::fs::PermissionsExt;

        let directory = TempDir::new().expect("tempdir should be created");
        let entry = write(directory.path(), "workspace/entry.yaml", "openapi: 3.1.0\n");
        let config = resolved_config(directory.path(), "");
        fs::set_permissions(&entry, fs::Permissions::from_mode(0o000))
            .expect("permissions should change");
        let mut sink = DiagnosticSink::new();
        assert!(load_graph(&config, &mut InputRecorder::off(), &mut sink).is_none());
        fs::set_permissions(&entry, fs::Permissions::from_mode(0o600))
            .expect("permissions should be restored");
        assert_eq!(sink.as_slice()[0].code, CODE_DOCUMENT_IO);
    }

    #[test]
    fn invalid_ref_and_schema_id_types_are_diagnostics() {
        for (document, code) in [
            (
                "openapi: 3.1.0\ncomponents:\n  schemas:\n    Pet:\n      $ref: 7\n",
                CODE_INVALID_REFERENCE,
            ),
            (
                "openapi: 3.1.0\ncomponents:\n  schemas:\n    Pet:\n      $id: 7\n      type: string\n",
                CODE_INVALID_REFERENCE,
            ),
            (
                "openapi: 3.1.0\ncomponents:\n  responses:\n    Bad:\n      $ref: false\n",
                CODE_INVALID_REFERENCE,
            ),
            (
                "openapi: 3.1.0\ncomponents:\n  schemas:\n    Pet:\n      $ref: 'http://['\n",
                CODE_INVALID_REFERENCE,
            ),
            (
                "openapi: 3.1.0\ncomponents:\n  schemas:\n    Pet:\n      $ref: '#/%'\n",
                CODE_INVALID_REFERENCE,
            ),
            (
                "openapi: 3.1.0\ncomponents:\n  schemas:\n    Pet:\n      $id: 'http://['\n      type: string\n",
                CODE_INVALID_REFERENCE,
            ),
            (
                "openapi: 3.1.0\ncomponents:\n  schemas:\n    Pet:\n      $ref: https://example.invalid/schema.json\n",
                CODE_REMOTE_UNAUTHORIZED,
            ),
            // Invalid $id inside an allOf element: the diagnostic propagates back
            // through the array-child walk, not the object-child walk.
            (
                "openapi: 3.1.0\ncomponents:\n  schemas:\n    Pet:\n      allOf:\n        - $id: 7\n          type: string\n",
                CODE_INVALID_REFERENCE,
            ),
        ] {
            let directory = TempDir::new().expect("tempdir should be created");
            write(directory.path(), "workspace/entry.yaml", document);
            let config = resolved_config(directory.path(), "");
            assert_load_code(&config, code);
        }
    }

    #[test]
    fn missing_reference_inherits_source_and_pointer_metadata() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    Pet:\n      $ref: missing.yaml#/Pet\n",
        );
        let config = resolved_config(directory.path(), "");
        let mut sink = DiagnosticSink::new();
        assert!(load_graph(&config, &mut InputRecorder::off(), &mut sink).is_none());
        let diagnostic = &sink.as_slice()[0];
        assert_eq!(diagnostic.code, CODE_DOCUMENT_IO);
        assert_eq!(
            diagnostic.source_id.as_deref(),
            Some("workspace/entry.yaml")
        );
        assert_eq!(
            diagnostic.json_pointer.as_deref(),
            Some("/components/schemas/Pet/$ref")
        );
    }

    #[test]
    fn walker_covers_arrays_skips_and_repeated_locations() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\ntags:\n  - name: one\ncomponents:\n  schemas:\n    Mixed:\n      allOf:\n        - type: object\n      prefixItems:\n        - type: string\n      items:\n        - type: number\n      example:\n        $ref: missing.yaml\n",
        );
        let config = resolved_config(directory.path(), "");
        let mut recorder = InputRecorder::off();
        let mut builder = GraphBuilder::new(
            &config,
            SourceHandle::Fs,
            FetcherHandle::None,
            &mut recorder,
        )
        .expect("builder");
        let entry_id = builder
            .load_document(&config.input)
            .expect("entry should load");
        let base = Rc::new(
            builder.documents[entry_id.0]
                .location
                .retrieval_url()
                .expect("file URL"),
        );
        let location = NodeLocation {
            doc_id: entry_id,
            json_pointer: String::new(),
        };
        let mut state = TraversalState::default();
        builder
            .walk_node(
                location.clone(),
                WalkContext::NonSchema,
                Rc::clone(&base),
                0,
                &mut state,
            )
            .expect("document should walk");
        builder
            .walk_node(
                location,
                WalkContext::NonSchema,
                Rc::clone(&base),
                0,
                &mut state,
            )
            .expect("visited location should be skipped");
        builder
            .walk_node(
                NodeLocation {
                    doc_id: entry_id,
                    json_pointer: String::new(),
                },
                WalkContext::Skip,
                Rc::clone(&base),
                0,
                &mut state,
            )
            .expect("skip context should return");
        builder
            .walk_node(
                NodeLocation {
                    doc_id: entry_id,
                    json_pointer: "/components/schemas/Mixed/items".to_owned(),
                },
                WalkContext::SchemaMap,
                Rc::clone(&base),
                0,
                &mut state,
            )
            .expect("schema-map array should be skipped");
        let error = builder
            .walk_node(
                NodeLocation {
                    doc_id: DocId(999),
                    json_pointer: "/missing".to_owned(),
                },
                WalkContext::Schema,
                base,
                0,
                &mut state,
            )
            .expect_err("missing node should fail");
        assert_eq!(error.code, CODE_POINTER);
    }

    #[test]
    fn walker_does_not_retain_scalar_visit_keys() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\ninfo:\n  title: Example\n  version: 1.0.0\n",
        );
        let config = resolved_config(directory.path(), "");
        let mut recorder = InputRecorder::off();
        let mut builder = GraphBuilder::new(
            &config,
            SourceHandle::Fs,
            FetcherHandle::None,
            &mut recorder,
        )
        .expect("builder");
        let entry_id = builder
            .load_document(&config.input)
            .expect("entry should load");
        let base = Rc::new(
            builder.documents[entry_id.0]
                .location
                .retrieval_url()
                .expect("file URL"),
        );
        builder
            .walk_node(
                NodeLocation {
                    doc_id: entry_id,
                    json_pointer: String::new(),
                },
                WalkContext::NonSchema,
                base,
                0,
                &mut TraversalState::default(),
            )
            .expect("document should walk");

        let mut retained = builder
            .visited
            .iter()
            .map(|key| key.location.json_pointer.as_ref())
            .collect::<Vec<_>>();
        retained.sort_unstable();
        assert_eq!(retained, ["", "/info"]);
    }

    #[test]
    fn load_document_reuses_a_cached_canonical_path_without_filesystem_access() {
        let directory = TempDir::new().expect("tempdir should be created");
        let entry = write(directory.path(), "workspace/entry.yaml", "openapi: 3.1.0\n");
        let config = resolved_config(directory.path(), "");
        let mut recorder = InputRecorder::off();
        let mut builder = GraphBuilder::new(
            &config,
            SourceHandle::Fs,
            FetcherHandle::None,
            &mut recorder,
        )
        .expect("builder");
        let id = builder.load_document(&entry).expect("entry should load");
        let canonical_path = builder.documents[id.0]
            .location
            .as_path()
            .expect("a filesystem document is located by path")
            .to_path_buf();
        fs::remove_file(&canonical_path).expect("cached document should be removable");

        assert_eq!(
            builder
                .load_document(&canonical_path)
                .expect("cached document should not touch the filesystem"),
            id
        );
    }

    #[cfg(unix)]
    #[test]
    fn load_document_reuses_a_cached_document_through_a_symlink_alias() {
        use std::os::unix::fs::symlink;

        let directory = TempDir::new().expect("tempdir should be created");
        let entry = write(directory.path(), "workspace/entry.yaml", "openapi: 3.1.0\n");
        let alias = directory.path().join("workspace/alias.yaml");
        symlink(&entry, &alias).expect("fixture symlink should be created");
        let config = resolved_config(directory.path(), "");
        let mut recorder = InputRecorder::off();
        let mut builder = GraphBuilder::new(
            &config,
            SourceHandle::Fs,
            FetcherHandle::None,
            &mut recorder,
        )
        .expect("builder");
        let id = builder.load_document(&entry).expect("entry should load");

        assert_eq!(
            builder
                .load_document(&alias)
                .expect("alias should reuse the cached document"),
            id
        );
    }

    #[test]
    fn document_parsers_cover_extensions_utf8_and_fallbacks() {
        assert_eq!(
            parse_document(
                &DocumentLocation::File(PathBuf::from("value.json")),
                br#"{"ok":true}"#,
                "json"
            )
            .expect("JSON document")
            .0,
            json!({ "ok": true })
        );
        assert_eq!(
            parse_document(
                &DocumentLocation::File(PathBuf::from("value.yaml")),
                b"ok: true\n",
                "yaml"
            )
            .expect("YAML document")
            .0,
            json!({ "ok": true })
        );
        assert_eq!(
            parse_document(
                &DocumentLocation::File(PathBuf::from("value.data")),
                br#"[1,2]"#,
                "fallback-json"
            )
            .expect("fallback JSON")
            .0,
            json!([1, 2])
        );
        assert_eq!(
            parse_document(
                &DocumentLocation::File(PathBuf::from("value.data")),
                b"ok: true\n",
                "fallback-yaml"
            )
            .expect("fallback YAML")
            .0,
            json!({ "ok": true })
        );
        assert_eq!(
            parse_yaml(&[0xff], "bad-utf8").expect_err("UTF-8").code,
            CODE_DOCUMENT_PARSE
        );
        let yaml_error = parse_yaml(b"value: [", "bad-yaml").expect_err("syntax");
        assert!(yaml_error.line.is_some());
        let json_error = parse_json(b"{", "bad-json").expect_err("syntax");
        assert!(json_error.line.is_some());
    }

    #[test]
    fn yaml_document_skips_one_leading_bom_and_preserves_mid_content_bom() {
        let temp = TempDir::new().expect("tempdir");
        let config = resolved_config(temp.path(), "");
        write(
            &config.workspace_root,
            "entry.yaml",
            "\u{feff}openapi: 3.1.0\ninfo:\n  title: \"before\u{feff}after\"\n  version: 1.0.0\npaths: {}\n",
        );

        let graph = load_ok(&config);

        assert_eq!(graph.entry().value["openapi"], "3.1.0");
        assert_eq!(graph.entry().value["info"]["title"], "before\u{feff}after");
    }

    #[test]
    fn extension_fallback_loads_json_named_yaml_with_one_warning() {
        let temp = TempDir::new().expect("tempdir");
        let config = resolved_json_config(temp.path());
        write(
            &config.workspace_root,
            "entry.json",
            "openapi: 3.1.0\ninfo:\n  title: API\n  version: 1.0.0\npaths: {}\n",
        );
        let mut sink = DiagnosticSink::new();

        let graph = load_graph(&config, &mut InputRecorder::off(), &mut sink)
            .expect("YAML fallback should load");

        assert_eq!(graph.entry().value["openapi"], "3.1.0");
        assert_eq!(sink.as_slice().len(), 1);
        let warning = &sink.as_slice()[0];
        assert_eq!(warning.code, "OASTS2007");
        assert_eq!(warning.severity, Severity::Warning);
        assert_eq!(warning.category, Category::Input);
        assert_eq!(warning.source_id.as_deref(), Some("workspace/entry.json"));
        assert_eq!(
            warning.message,
            "document 'workspace/entry.json' has extension '.json' but parsed as YAML"
        );
    }

    #[test]
    fn extension_fallback_loads_yaml_named_json_with_one_warning() {
        let temp = TempDir::new().expect("tempdir");
        let config = resolved_config(temp.path(), "");
        write(
            &config.workspace_root,
            "entry.yaml",
            r#"{"openapi":"3.1.0","info":{"title":"\uD834\uDD1E","version":"1.0.0"},"paths":{}}"#,
        );
        let mut sink = DiagnosticSink::new();

        let graph = load_graph(&config, &mut InputRecorder::off(), &mut sink)
            .expect("JSON fallback should load");

        assert_eq!(graph.entry().value["info"]["title"], "𝄞");
        assert_eq!(sink.as_slice().len(), 1);
        let warning = &sink.as_slice()[0];
        assert_eq!(warning.code, "OASTS2007");
        assert_eq!(warning.severity, Severity::Warning);
        assert_eq!(warning.source_id.as_deref(), Some("workspace/entry.yaml"));
        assert_eq!(
            warning.message,
            "document 'workspace/entry.yaml' has extension '.yaml' but parsed as JSON"
        );
    }

    #[test]
    fn matching_document_extensions_emit_no_fallback_warning() {
        let yaml_temp = TempDir::new().expect("tempdir");
        let yaml_config = resolved_config(yaml_temp.path(), "");
        write(
            &yaml_config.workspace_root,
            "entry.yaml",
            "openapi: 3.1.0\ninfo: { title: API, version: 1.0.0 }\npaths: {}\n",
        );
        load_ok(&yaml_config);

        let json_temp = TempDir::new().expect("tempdir");
        let json_config = resolved_json_config(json_temp.path());
        write(
            &json_config.workspace_root,
            "entry.json",
            r#"{"openapi":"3.1.0","info":{"title":"API","version":"1.0.0"},"paths":{}}"#,
        );
        load_ok(&json_config);
    }

    #[test]
    fn extension_fallback_reports_combined_error_when_both_parsers_fail() {
        let temp = TempDir::new().expect("tempdir");
        let config = resolved_json_config(temp.path());
        write(&config.workspace_root, "entry.json", "value: [\n");

        let diagnostic = assert_load_code(&config, CODE_DOCUMENT_PARSE);

        assert!(
            diagnostic
                .message
                .starts_with("document is neither valid JSON nor YAML: invalid JSON document:")
        );
        assert!(diagnostic.message.contains("; invalid YAML document:"));
    }

    #[test]
    fn uri_and_pointer_helpers_cover_rejections_and_boundaries() {
        let base = Url::parse("file:///tmp/base.yaml").expect("base URL");
        assert_eq!(
            resolve_identity_uri(&base, "http://[", Some("source"), Some("/$ref"))
                .expect_err("invalid URI")
                .code,
            CODE_INVALID_REFERENCE
        );
        // Joining is identity work and says nothing about retrievability — a remote URI joins
        // cleanly here and is refused below, where something would actually be read.
        assert_eq!(
            resolve_identity_uri(
                &base,
                "https://example.invalid/x",
                Some("source"),
                Some("/$ref"),
            )
            .expect("remote URI joins")
            .as_str(),
            "https://example.invalid/x"
        );
        assert!(file_url(Path::new("relative/path")).is_err());
        // The fragment addresses a node inside the retrieved document, so it is not part of what
        // is retrieved and never reaches the host.
        let remote = Url::parse("https://example.invalid/x#/a").expect("remote URL");
        assert_eq!(
            retrieval_from_url(&remote, Origin::Local, Some("source"), Some("/$ref"))
                .expect("remote URL"),
            Retrieval::Remote(Url::parse("https://example.invalid/x").expect("retrievable URL"))
        );
        let nonlocal = Url::parse("file://example.invalid/path").expect("file URL");
        assert_eq!(
            retrieval_from_url(&nonlocal, Origin::Local, Some("source"), Some("/$ref"))
                .expect_err("non-local file URL")
                .code,
            CODE_INVALID_REFERENCE
        );
        let local = Url::parse("file:///tmp/entry.yaml").expect("file URL");
        assert_eq!(
            retrieval_from_url(&local, Origin::Retrieved, Some("source"), Some("/$ref"))
                .expect_err("a retrieved document may not reach the filesystem")
                .code,
            CODE_LOCAL_FROM_RETRIEVED
        );
        let opaque = Url::parse("urn:example:schema").expect("URN");
        assert_eq!(
            retrieval_from_url(&opaque, Origin::Local, Some("source"), Some("/$ref"))
                .expect_err("unreadable scheme")
                .code,
            CODE_INVALID_REFERENCE
        );

        for (url, expected) in [
            ("file:///tmp/a", Ok("")),
            ("file:///tmp/a#/a%20b", Ok("/a b")),
            ("file:///tmp/a#name", Err(CODE_INVALID_REFERENCE)),
            ("file:///tmp/a#/%", Err(CODE_INVALID_REFERENCE)),
            ("file:///tmp/a#/%GG", Err(CODE_INVALID_REFERENCE)),
            ("file:///tmp/a#/%FF", Err(CODE_INVALID_REFERENCE)),
            ("file:///tmp/a#/~2", Err(CODE_INVALID_REFERENCE)),
        ] {
            let url = Url::parse(url).expect("test URL");
            match expected {
                Ok(pointer) => assert_eq!(
                    pointer_from_url(&url, Some("source"), Some("/$ref")).expect("valid pointer"),
                    pointer
                ),
                Err(code) => assert_eq!(
                    pointer_from_url(&url, Some("source"), Some("/$ref"))
                        .expect_err("invalid pointer")
                        .code,
                    code
                ),
            }
        }

        assert_eq!(percent_decode("%41%4a%4A"), Ok("AJJ".to_owned()));
        assert_eq!(hex_value(b'0'), Some(0));
        assert_eq!(hex_value(b'f'), Some(15));
        assert_eq!(hex_value(b'F'), Some(15));
        assert_eq!(hex_value(b'g'), None);
    }

    #[test]
    fn json_pointer_helpers_cover_arrays_scalars_and_escaping() {
        let value = json!({ "array": ["zero"], "object": { "a/b~c": 7 }, "scalar": true });
        assert_eq!(evaluate_pointer(&value, "").expect("root"), &value);
        assert_eq!(
            evaluate_pointer(&value, "/object/a~1b~0c").expect("escaped key"),
            &json!(7)
        );
        assert_eq!(evaluate_pointer(&value, "/array/0").expect("array"), "zero");
        for pointer in [
            "not-a-pointer",
            "/missing",
            "/array/",
            "/array/00",
            "/array/nope",
            "/array/184467440737095516160",
            "/array/1",
            "/scalar/child",
            "/~",
        ] {
            assert!(evaluate_pointer(&value, pointer).is_err(), "{pointer}");
        }
        assert_eq!(append_pointer("/root", "a/b~c"), "/root/a~1b~0c");
        for index in [0, 9, 10, usize::MAX] {
            assert_eq!(
                append_pointer_index("/root", index),
                format!("/root/{index}")
            );
        }
        assert_eq!(unescape_pointer_token("plain"), Ok("plain".to_owned()));
        assert!(validate_pointer("bad").is_err());
    }

    #[test]
    fn context_and_diagnostic_helpers_cover_every_variant() {
        let object = json!({});
        let array = json!([]);
        let boolean = json!(true);
        let string = json!("s");
        for context in [
            WalkContext::Schema,
            WalkContext::NonSchema,
            WalkContext::Example,
            WalkContext::NonSchemaMap,
            WalkContext::ExampleMap,
            WalkContext::CallbackMap,
            WalkContext::LinkMap,
            WalkContext::Link,
            WalkContext::SchemaMap,
            WalkContext::SchemaArray,
            WalkContext::Skip,
        ] {
            let expected = if context == WalkContext::Schema {
                PositionKind::Schema
            } else {
                PositionKind::NonSchema
            };
            assert_eq!(context.position(), expected);
            assert_eq!(
                context.reads_references(),
                !matches!(
                    context,
                    WalkContext::SchemaMap | WalkContext::SchemaArray | WalkContext::Skip
                )
            );
        }
        for (context, expected) in [
            (WalkContext::Schema, WalkContext::Schema),
            (WalkContext::SchemaArray, WalkContext::Schema),
            (WalkContext::NonSchema, WalkContext::NonSchema),
            (WalkContext::Example, WalkContext::NonSchema),
            (WalkContext::NonSchemaMap, WalkContext::NonSchema),
            (WalkContext::ExampleMap, WalkContext::NonSchema),
            (WalkContext::CallbackMap, WalkContext::NonSchema),
            (WalkContext::LinkMap, WalkContext::NonSchema),
            (WalkContext::Link, WalkContext::NonSchema),
            (WalkContext::SchemaMap, WalkContext::Skip),
            (WalkContext::Skip, WalkContext::Skip),
        ] {
            assert_eq!(array_child_context(context), expected, "{context:?}");
        }
        assert_eq!(
            child_context(WalkContext::SchemaMap, "", "x", &object, true),
            WalkContext::Schema
        );
        assert_eq!(
            child_context(WalkContext::SchemaArray, "", "x", &object, true),
            WalkContext::Schema
        );
        assert_eq!(
            child_context(WalkContext::Skip, "", "x", &object, true),
            WalkContext::Skip
        );
        // A map member is the object the map holds, whatever its name.
        for name in [
            "schema",
            "itemSchema",
            "example",
            "value",
            "examples",
            "dataValue",
            "headers",
            "x-extension",
        ] {
            for (context, expected) in [
                (WalkContext::NonSchemaMap, WalkContext::NonSchema),
                (WalkContext::ExampleMap, WalkContext::Example),
                (WalkContext::CallbackMap, WalkContext::NonSchemaMap),
                (WalkContext::LinkMap, WalkContext::Link),
            ] {
                assert_eq!(
                    child_context(context, "/components/headers", name, &object, true),
                    expected,
                    "{context:?} {name}"
                );
            }
        }
        for (context, pointer, name, value, expected) in [
            (
                WalkContext::NonSchema,
                "",
                "schema",
                &object,
                WalkContext::Schema,
            ),
            (
                WalkContext::NonSchema,
                "/paths/~1events/get/responses/200/content/application~1jsonl",
                "itemSchema",
                &object,
                WalkContext::Schema,
            ),
            (
                WalkContext::NonSchema,
                "/components",
                "schemas",
                &object,
                WalkContext::SchemaMap,
            ),
            (
                WalkContext::NonSchema,
                "",
                "schemas",
                &object,
                WalkContext::NonSchema,
            ),
            (
                WalkContext::NonSchema,
                "",
                "example",
                &object,
                WalkContext::Skip,
            ),
            (
                WalkContext::NonSchema,
                "",
                "value",
                &object,
                WalkContext::Skip,
            ),
            (
                WalkContext::NonSchema,
                "",
                "examples",
                &object,
                WalkContext::ExampleMap,
            ),
            (
                WalkContext::NonSchema,
                "",
                "examples",
                &array,
                WalkContext::NonSchema,
            ),
            (
                WalkContext::NonSchema,
                "",
                "callbacks",
                &object,
                WalkContext::CallbackMap,
            ),
            (
                WalkContext::NonSchema,
                "",
                "headers",
                &string,
                WalkContext::NonSchema,
            ),
            (
                WalkContext::NonSchema,
                "",
                "dataValue",
                &object,
                WalkContext::NonSchema,
            ),
            (
                WalkContext::NonSchema,
                "",
                "other",
                &object,
                WalkContext::NonSchema,
            ),
            (
                WalkContext::Example,
                "",
                "dataValue",
                &object,
                WalkContext::Skip,
            ),
            (
                WalkContext::Example,
                "",
                "value",
                &object,
                WalkContext::Skip,
            ),
            (
                WalkContext::Example,
                "",
                "x-extension",
                &object,
                WalkContext::Skip,
            ),
            (
                WalkContext::NonSchema,
                "",
                "x-schema",
                &object,
                WalkContext::Skip,
            ),
            (
                WalkContext::Link,
                "",
                "x-extension",
                &object,
                WalkContext::Skip,
            ),
            (
                WalkContext::Link,
                "",
                "parameters",
                &object,
                WalkContext::Skip,
            ),
            (
                WalkContext::Link,
                "",
                "requestBody",
                &object,
                WalkContext::Skip,
            ),
            (
                WalkContext::Link,
                "",
                "server",
                &object,
                WalkContext::NonSchema,
            ),
            (
                WalkContext::NonSchema,
                "",
                "links",
                &object,
                WalkContext::LinkMap,
            ),
            (
                WalkContext::NonSchema,
                "",
                "parameters",
                &array,
                WalkContext::NonSchema,
            ),
        ] {
            assert_eq!(
                child_context(context, pointer, name, value, true),
                expected,
                "{context:?} {pointer} {name}"
            );
        }
        for name in [
            "paths",
            "webhooks",
            "responses",
            "parameters",
            "requestBodies",
            "headers",
            "securitySchemes",
            "pathItems",
            "mediaTypes",
            "content",
            "encoding",
            "additionalOperations",
            "variables",
        ] {
            assert_eq!(
                child_context(WalkContext::NonSchema, "", name, &object, true),
                WalkContext::NonSchemaMap,
                "{name}"
            );
        }
        assert_eq!(
            child_context(
                WalkContext::NonSchema,
                "/paths/~1events/get/responses/200/content/application~1jsonl",
                "itemSchema",
                &object,
                false
            ),
            WalkContext::NonSchema
        );
        assert!(!reads_item_schema(None));
        assert!(!reads_item_schema(Some(OasVersion::V3_1)));
        assert!(reads_item_schema(Some(OasVersion::V3_2)));
        for name in [
            "properties",
            "patternProperties",
            "dependentSchemas",
            "$defs",
            "definitions",
        ] {
            assert_eq!(
                child_context(WalkContext::Schema, "", name, &object, true),
                WalkContext::SchemaMap
            );
        }
        for name in ["allOf", "anyOf", "oneOf", "prefixItems"] {
            assert_eq!(
                child_context(WalkContext::Schema, "", name, &array, true),
                WalkContext::SchemaArray
            );
        }
        for name in [
            "items",
            "contains",
            "not",
            "if",
            "then",
            "else",
            "propertyNames",
            "additionalProperties",
            "unevaluatedProperties",
            "unevaluatedItems",
            "contentSchema",
        ] {
            assert_eq!(
                child_context(WalkContext::Schema, "", name, &object, true),
                WalkContext::Schema
            );
            assert_eq!(
                child_context(WalkContext::Schema, "", name, &array, true),
                WalkContext::SchemaArray
            );
        }
        assert_eq!(
            child_context(WalkContext::Schema, "", "items", &boolean, true),
            WalkContext::Schema
        );
        assert_eq!(
            child_context(WalkContext::Schema, "", "title", &object, true),
            WalkContext::Skip
        );

        let input = input_error(CODE_DOCUMENT_PARSE, "bad", Some("source"), Some("/pointer"));
        assert_eq!(input.source_id.as_deref(), Some("source"));
        assert_eq!(input.json_pointer.as_deref(), Some("/pointer"));
        let io = io_error(CODE_DOCUMENT_IO, "bad", Some("source"), Some("/pointer"));
        assert_eq!(io.source_id.as_deref(), Some("source"));
        assert_eq!(io.json_pointer.as_deref(), Some("/pointer"));
        assert_eq!(to_u32(usize::MAX), u32::MAX);
        assert_eq!(encode_relative_path(Path::new("/")), Ok(String::new()));
    }

    #[test]
    fn a_reference_from_another_document_into_a_converted_one_moves_to_its_image() {
        let mut forward = ForwardMap::default();
        forward.insert(
            "/definitions".to_owned(),
            Some("/components/schemas".to_owned()),
        );
        forward.insert("/parameters/Gone".to_owned(), None);
        forward.insert(
            "/parameters/Moved".to_owned(),
            Some("/components/parameters/Nowhere".to_owned()),
        );
        let converted = |origin: DocumentOrigin| Document {
            id: DocId(1),
            location: DocumentLocation::File(PathBuf::from("/workspace/other.yaml")),
            source_id: "workspace/other.yaml".to_owned(),
            value: json!({
                "openapi": "3.0.4",
                "paths": { "/a": {} },
                "components": { "schemas": { "Pet": { "type": "string" } } }
            }),
            sha256: [0; 32],
            byte_len: 0,
            oas_version: Some(OasVersion::V3_0),
            self_uri: None,
            origin,
        };
        let swagger = converted(DocumentOrigin::Swagger2(Box::new(Swagger2Origin {
            reverse: Arc::new(PointerMap::default()),
            forward,
        })));
        let openapi = converted(DocumentOrigin::OpenApi);
        let forwarded = |document: &Document, reference: &str, pointer: &str| {
            let url = Url::parse("file:///workspace/other.yaml")
                .expect("a file URL")
                .join(reference)
                .expect("the reference resolves");
            let target = NodeLocation {
                doc_id: DocId(1),
                json_pointer: pointer.to_owned(),
            };
            document
                .forwarded(reference, &url, target)
                .map(|target| target.json_pointer)
                .map_err(|diagnostic| {
                    (
                        diagnostic.code,
                        diagnostic.severity,
                        diagnostic.message,
                        diagnostic.source_id.map(String::from),
                        diagnostic.json_pointer.map(String::from),
                    )
                })
        };
        type Forwarded = Result<
            String,
            (
                &'static str,
                Severity,
                String,
                Option<String>,
                Option<String>,
            ),
        >;
        let unresolved = |pointer: &str| -> Forwarded {
            Err((
                CODE_POINTER,
                Severity::Error,
                format!("JSON Pointer '{pointer}' does not resolve"),
                Some("workspace/other.yaml".to_owned()),
                Some(pointer.to_owned()),
            ))
        };
        let moved = |pointer: &str| -> Forwarded { Ok(pointer.to_owned()) };

        let cases = [
            (
                "other.yaml#/definitions/Pet",
                "/definitions/Pet",
                moved("/components/schemas/Pet"),
            ),
            (
                "other.yaml#/definitions/Pet/type",
                "/definitions/Pet/type",
                moved("/components/schemas/Pet/type"),
            ),
            ("other.yaml#/paths/~1a", "/paths/~1a", moved("/paths/~1a")),
            (
                "other.yaml#/paths/~1missing",
                "/paths/~1missing",
                moved("/paths/~1missing"),
            ),
            ("other.yaml", "", moved("")),
            ("other.yaml#", "", moved("")),
            (
                "other.yaml#/parameters/Gone/in",
                "/parameters/Gone/in",
                unresolved("/parameters/Gone/in"),
            ),
            (
                "other.yaml#/parameters/Moved",
                "/parameters/Moved",
                unresolved("/parameters/Moved"),
            ),
            (
                "other.yaml#/definitions/Missing",
                "/definitions/Missing",
                unresolved("/definitions/Missing"),
            ),
            // A reference naming its own document by fragment was rewritten by the conversion, and an anchor is no pointer.
            (
                "#/definitions/Pet",
                "/definitions/Pet",
                moved("/definitions/Pet"),
            ),
            ("", "/definitions/Pet", moved("/definitions/Pet")),
            (
                "other.yaml#Pet",
                "/components/schemas/Pet",
                moved("/components/schemas/Pet"),
            ),
        ];
        for (reference, pointer, expected) in cases {
            assert_eq!(
                forwarded(&swagger, reference, pointer),
                expected,
                "{reference}"
            );
        }
        assert_eq!(
            forwarded(&openapi, "other.yaml#/definitions/Pet", "/definitions/Pet"),
            moved("/definitions/Pet")
        );
    }

    #[test]
    fn graph_and_target_base_cover_defensive_resolution_paths() {
        let document = Document {
            id: DocId(0),
            location: DocumentLocation::File(PathBuf::from("relative.yaml")),
            source_id: "workspace/relative.yaml".to_owned(),
            value: json!({}),
            sha256: [0; 32],
            byte_len: 0,
            oas_version: None,
            self_uri: None,
            origin: DocumentOrigin::OpenApi,
        };
        let graph = DocumentGraph {
            source: SourceHandle::Fs,
            documents: vec![document],
            path_to_id: HashMap::new(),
            uri_to_id: HashMap::new(),
            identifiers: IdentifierRegistry::default(),
            entry_id: DocId(0),
            edges: Vec::new(),
            workspace_root: PathBuf::from("workspace"),
            allow_roots: Vec::new(),
            max_ref_depth: 64,
        };
        assert_eq!(
            graph
                .resolve(DocId(0), "#")
                .expect_err("relative canonical path should fail")
                .code,
            CODE_INVALID_REFERENCE
        );

        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.json",
            r#"{"$id":"./sub/base.json","arr":[{"x":1}],"allOf":[{"type":"string"}],"scalar":true}"#,
        );
        let mut config = resolved_config(directory.path(), "");
        config.input = directory.path().join("workspace/entry.json");
        let mut recorder = InputRecorder::off();
        let mut builder = GraphBuilder::new(
            &config,
            SourceHandle::Fs,
            FetcherHandle::None,
            &mut recorder,
        )
        .expect("builder");
        let id = builder
            .load_document(&config.input)
            .expect("document should load");

        for (pointer, position) in [
            ("", PositionKind::Schema),
            ("/arr/0/x", PositionKind::Schema),
            ("/arr/0", PositionKind::NonSchema),
            ("/allOf/0", PositionKind::Schema),
        ] {
            let base = builder
                .base_at_target(
                    &NodeLocation {
                        doc_id: id,
                        json_pointer: pointer.to_owned(),
                    },
                    position,
                )
                .expect("target base should resolve");
            assert_eq!(base.scheme(), "file");
        }
        for pointer in ["/~2", "/arr/nope", "/scalar/child"] {
            assert!(
                builder
                    .base_at_target(
                        &NodeLocation {
                            doc_id: id,
                            json_pointer: pointer.to_owned(),
                        },
                        PositionKind::Schema,
                    )
                    .is_err(),
                "{pointer}"
            );
        }

        Rc::get_mut(&mut builder.documents[id.0])
            .expect("the builder owns the only document handle")
            .value["$id"] = json!(7);
        assert_eq!(
            builder
                .base_at_target(
                    &NodeLocation {
                        doc_id: id,
                        json_pointer: "/arr".to_owned(),
                    },
                    PositionKind::Schema,
                )
                .expect_err("non-string ID should fail")
                .code,
            CODE_INVALID_REFERENCE
        );
        Rc::get_mut(&mut builder.documents[id.0])
            .expect("the builder owns the only document handle")
            .location = DocumentLocation::File(PathBuf::from("relative.json"));
        assert_eq!(
            builder
                .base_at_target(
                    &NodeLocation {
                        doc_id: id,
                        json_pointer: String::new(),
                    },
                    PositionKind::Schema,
                )
                .expect_err("relative path should fail")
                .code,
            CODE_INVALID_REFERENCE
        );
    }

    #[cfg(unix)]
    #[test]
    fn configured_entry_accepts_non_unicode_relative_paths() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let path = PathBuf::from(OsString::from_vec(vec![0xff]));
        assert_eq!(
            configured_entry_location(&path).expect("path"),
            Retrieval::File(path)
        );
        assert_eq!(
            configured_entry_location(Path::new("relative.yaml")).expect("relative path"),
            Retrieval::File(PathBuf::from("relative.yaml"))
        );
        let file = Url::parse("file:///tmp/entry.yaml").expect("file URL");
        assert_eq!(
            configured_entry_location(Path::new(file.as_str())).expect("file path"),
            Retrieval::File(PathBuf::from("/tmp/entry.yaml"))
        );
        let remote = Url::parse("https://example.invalid/openapi.yaml").expect("remote URL");
        assert_eq!(
            configured_entry_location(Path::new(remote.as_str())).expect("retrievable entry"),
            Retrieval::Remote(remote)
        );
    }

    /// A retriever that answers from a fixed table and records every request it was asked for.
    ///
    /// Recording is what pins the properties a returned value cannot state: that authorization is
    /// spent before a request leaves, and that an `$id` naming a URI is not a request to fetch it.
    #[derive(Debug)]
    struct RecordingFetcher {
        answers: BTreeMap<String, Result<FetchStep, String>>,
        requests: std::sync::Mutex<Vec<String>>,
    }

    impl RecordingFetcher {
        fn new<'a>(
            answers: impl IntoIterator<Item = (&'a str, Result<FetchStep, String>)>,
        ) -> Arc<Self> {
            Arc::new(Self {
                answers: answers
                    .into_iter()
                    .map(|(url, answer)| (url.to_owned(), answer))
                    .collect(),
                requests: std::sync::Mutex::new(Vec::new()),
            })
        }

        /// Answers nothing, so any request at all is a failed retrieval.
        ///
        /// Built directly rather than through `new`: instantiating that generic over an empty
        /// iterator leaves its mapping closure with no execution, which the coverage gate reads as
        /// an uncovered line in a file that has none.
        fn silent() -> Arc<Self> {
            Arc::new(Self {
                answers: BTreeMap::new(),
                requests: std::sync::Mutex::new(Vec::new()),
            })
        }

        fn requests(&self) -> Vec<String> {
            self.requests
                .lock()
                .expect("no test panics while holding the lock")
                .clone()
        }
    }

    impl RemoteFetcher for RecordingFetcher {
        fn fetch_once(&self, url: &str, _policy: &FetchPolicy) -> Result<FetchStep, String> {
            self.requests
                .lock()
                .expect("no test panics while holding the lock")
                .push(url.to_owned());
            self.answers
                .get(url)
                .cloned()
                .unwrap_or_else(|| Err("the connection was refused".to_owned()))
        }
    }

    /// A scan of a locally read document, with nothing pinned.
    fn unpinned_scan<'a>(source_id: &'a str, pins: &'a BTreeMap<String, String>) -> AnchorScan<'a> {
        AnchorScan {
            doc_id: DocId(4),
            source_id,
            claims: ResourceClaims {
                pinned: pins,
                own_uri: None,
                own_file: None,
                source: &SourceHandle::Fs,
                workspace_root: Path::new("/"),
                allow_roots: &[],
                loaded_uris: Box::leak(Box::default()),
            },
            item_schema: true,
        }
    }

    fn body(document: &str) -> Result<FetchStep, String> {
        Ok(FetchStep::Body(document.as_bytes().to_vec()))
    }

    /// The `remote.integrity` value pinning `document`.
    fn pin(document: &str) -> String {
        format!(
            "{INTEGRITY_PREFIX}{}",
            crate::emit::lower_hex(&Sha256::digest(document.as_bytes()))
        )
    }

    /// A `remote` block authorizing `hosts`, carrying `options`, and pinning each `(uri, body)`.
    fn remote_block(hosts: &[&str], options: &str, pins: &[(&str, &str)]) -> String {
        let mut block = format!("remote:\n  allowHosts: [{}]\n{options}", hosts.join(", "));
        if !pins.is_empty() {
            block.push_str("  integrity:\n");
            for (uri, document) in pins {
                block.push_str(&format!("    \"{uri}\": \"{}\"\n", pin(document)));
            }
        }
        block
    }

    /// A config whose entry is retrieved rather than read.
    fn retrieved_entry_config(root: &Path, uri: &str, extra: &str) -> ResolvedConfig {
        fs::create_dir_all(root.join("workspace")).expect("workspace should be created");
        let config = format!(
            "schemaVersion: 1\nworkspaceRoot: workspace\ninput: {{ url: \"{uri}\" }}\noutput: generated\n{extra}"
        );
        let path = write(root, "oasts.yaml", &config);
        load_single(Some(&path), root).expect("fixture config should resolve")
    }

    fn load_retrieving(
        config: &ResolvedConfig,
        fetcher: &Arc<RecordingFetcher>,
    ) -> (Option<DocumentGraph>, Vec<Diagnostic>) {
        let mut sink = DiagnosticSink::new();
        let handle = FetcherHandle::from(Arc::clone(fetcher) as Arc<dyn RemoteFetcher>);
        let graph = load_graph_with_host(
            config,
            SourceHandle::Fs,
            handle,
            &mut InputRecorder::off(),
            &mut sink,
        );
        (graph, sink.into_sorted_vec())
    }

    fn assert_retrieval_code(
        config: &ResolvedConfig,
        fetcher: &Arc<RecordingFetcher>,
        code: &str,
    ) -> Diagnostic {
        let (graph, diagnostics) = load_retrieving(config, fetcher);
        assert!(graph.is_none());
        let diagnostic = diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == code)
            .expect("expected a retrieval diagnostic code")
            .clone();
        assert_eq!(diagnostic.category, Category::Input);
        diagnostic
    }

    const ENTRY_URI: &str = "https://specs.example.test/openapi.yaml";
    const OTHER_URI: &str = "https://mirror.example.test/openapi.yaml";
    const ENTRY_DOCUMENT: &str =
        "openapi: 3.1.0\ncomponents:\n  schemas:\n    Pet:\n      type: string\n";

    /// A referenced URI that is refused or cannot be retrieved is reported at the `$ref` that asked for it, and one that served bytes which are at fault is reported against that URI.
    #[test]
    fn a_referenced_uri_failure_is_reported_where_it_can_be_fixed() {
        const PET_URI: &str = "https://cdn.example.test/pet.yaml";
        const PET: &str = "Pet: { type: string }\n";
        const AT_REF: (&str, Option<&str>) =
            ("workspace/entry.yaml", Some("/components/schemas/Pet/$ref"));
        let oversized = format!("{PET}# {}\n", "x".repeat(1_100));
        let redirect = Ok(FetchStep::Redirect(
            "https://elsewhere.example.test/pet.yaml".to_owned(),
        ));
        for (answer, pinned, extra, seated, code, (source, pointer)) in [
            (None, None, "", true, "OASTS2024", AT_REF),
            (Some(redirect), None, "", true, "OASTS2021", AT_REF),
            (None, None, "", false, "OASTS2025", AT_REF),
            (Some(body(PET)), None, "", true, "OASTS2022", AT_REF),
            (
                Some(body(PET)),
                Some("Pet: { type: integer }\n"),
                "",
                true,
                "OASTS2023",
                AT_REF,
            ),
            (
                Some(body(PET)),
                Some(PET),
                "limits:\n  maxDocuments: 1\n",
                true,
                "OASTS2013",
                AT_REF,
            ),
            // A retriever that enforces the transfer cap fails the request instead, as an `OASTS2024` at the `$ref`; this is the core's own check, for one that does not.
            (
                Some(body(&oversized)),
                Some(oversized.as_str()),
                "limits:\n  maxDocumentBytes: 1024\n",
                true,
                "OASTS2011",
                (PET_URI, None),
            ),
            (
                Some(body("Pet: [\n")),
                Some("Pet: [\n"),
                "",
                true,
                "OASTS2003",
                (PET_URI, None),
            ),
        ] {
            let directory = TempDir::new().expect("tempdir should be created");
            write(
                directory.path(),
                "workspace/entry.yaml",
                &format!(
                    "openapi: 3.1.0\ncomponents:\n  schemas:\n    Pet:\n      $ref: {PET_URI}#/Pet\n"
                ),
            );
            let pins = pinned.map(|document| (PET_URI, document));
            let config = resolved_config(
                directory.path(),
                &format!(
                    "{extra}{}",
                    remote_block(&["cdn.example.test"], "", pins.as_slice())
                ),
            );
            let fetcher = RecordingFetcher::new(answer.map(|answer| (PET_URI, answer)));
            let handle = if seated {
                FetcherHandle::from(fetcher as Arc<dyn RemoteFetcher>)
            } else {
                FetcherHandle::None
            };
            let diagnostic = reported_error(&config, handle);
            assert_eq!(
                (
                    diagnostic.code,
                    diagnostic.source_id.as_deref(),
                    diagnostic.json_pointer.as_deref()
                ),
                (code, Some(source), pointer),
                "{code}"
            );
        }
    }

    #[test]
    fn a_retrieved_entry_is_identified_by_the_uri_that_was_requested() {
        let directory = TempDir::new().expect("tempdir should be created");
        let fetcher = RecordingFetcher::new([(ENTRY_URI, body(ENTRY_DOCUMENT))]);
        let config = retrieved_entry_config(
            directory.path(),
            ENTRY_URI,
            &remote_block(&["specs.example.test"], "", &[(ENTRY_URI, ENTRY_DOCUMENT)]),
        );

        let (graph, diagnostics) = load_retrieving(&config, &fetcher);

        let graph = graph.expect("a pinned, authorized entry loads");
        assert_eq!(diagnostics, Vec::new());
        assert_eq!(graph.entry().source_id, ENTRY_URI);
        assert_eq!(
            graph.entry().location,
            DocumentLocation::Remote(Url::parse(ENTRY_URI).expect("entry URI"))
        );
        assert_eq!(fetcher.requests(), [ENTRY_URI]);
    }

    #[test]
    fn a_host_the_config_does_not_list_is_refused_before_anything_leaves() {
        let directory = TempDir::new().expect("tempdir should be created");
        let fetcher = RecordingFetcher::new([(ENTRY_URI, body(ENTRY_DOCUMENT))]);
        let config = retrieved_entry_config(
            directory.path(),
            ENTRY_URI,
            &remote_block(
                &["elsewhere.example.test"],
                "",
                &[(ENTRY_URI, ENTRY_DOCUMENT)],
            ),
        );

        let diagnostic = assert_retrieval_code(&config, &fetcher, CODE_REMOTE_UNAUTHORIZED);

        assert!(
            diagnostic
                .message
                .contains("'specs.example.test' is not listed in remote.allowHosts"),
            "{}",
            diagnostic.message
        );
        assert_eq!(fetcher.requests(), Vec::<String>::new());
    }

    #[test]
    fn a_redirect_to_a_uri_carrying_credentials_is_refused_without_echoing_them() {
        let directory = TempDir::new().expect("tempdir should be created");
        let fetcher = RecordingFetcher::new([(
            ENTRY_URI,
            Ok(FetchStep::Redirect(
                "https://reader:hunter2@mirror.example.test/openapi.yaml".to_owned(),
            )),
        )]);
        let config = retrieved_entry_config(
            directory.path(),
            ENTRY_URI,
            &remote_block(
                &["specs.example.test", "mirror.example.test"],
                "",
                &[(ENTRY_URI, ENTRY_DOCUMENT)],
            ),
        );

        let diagnostic = assert_retrieval_code(&config, &fetcher, CODE_REMOTE_UNAUTHORIZED);

        assert!(
            diagnostic.message.contains("carries credentials"),
            "{}",
            diagnostic.message
        );
        // A redirect target is chosen by whatever answered the request, and this message lands in
        // a CI log.
        assert!(
            !diagnostic.message.contains("hunter2"),
            "{}",
            diagnostic.message
        );
        assert!(
            !diagnostic.message.contains("reader"),
            "{}",
            diagnostic.message
        );
        assert_eq!(fetcher.requests(), [ENTRY_URI]);
    }

    #[test]
    fn a_plain_http_uri_is_refused_until_the_config_admits_one() {
        const INSECURE_URI: &str = "http://specs.example.test/openapi.yaml";
        let directory = TempDir::new().expect("tempdir should be created");
        let fetcher = RecordingFetcher::new([(INSECURE_URI, body(ENTRY_DOCUMENT))]);
        let refused = retrieved_entry_config(
            directory.path(),
            INSECURE_URI,
            &remote_block(
                &["specs.example.test"],
                "",
                &[(INSECURE_URI, ENTRY_DOCUMENT)],
            ),
        );

        let diagnostic = assert_retrieval_code(&refused, &fetcher, CODE_REMOTE_UNAUTHORIZED);
        assert!(
            diagnostic.message.contains("remote.allowInsecure"),
            "{}",
            diagnostic.message
        );
        assert_eq!(fetcher.requests(), Vec::<String>::new());

        let admitted = retrieved_entry_config(
            directory.path(),
            INSECURE_URI,
            &remote_block(
                &["specs.example.test"],
                "  allowInsecure: true\n",
                &[(INSECURE_URI, ENTRY_DOCUMENT)],
            ),
        );
        let (graph, _) = load_retrieving(&admitted, &fetcher);
        assert!(graph.is_some());
    }

    #[test]
    fn an_authorized_uri_with_no_pin_is_refused_and_handed_the_pin_it_wants() {
        let directory = TempDir::new().expect("tempdir should be created");
        let fetcher = RecordingFetcher::new([(ENTRY_URI, body(ENTRY_DOCUMENT))]);
        let config = retrieved_entry_config(
            directory.path(),
            ENTRY_URI,
            &remote_block(&["specs.example.test"], "", &[]),
        );

        let diagnostic = assert_retrieval_code(&config, &fetcher, CODE_REMOTE_UNPINNED);

        // The whole entry, key and value, so recording it is a copy out of the diagnostic rather
        // than a transcription — and so the compiler is the only place the digest comes from.
        let entry = format!("\"{ENTRY_URI}\": \"{}\"", pin(ENTRY_DOCUMENT));
        assert!(
            diagnostic.message.contains(&entry),
            "{}",
            diagnostic.message
        );
        // The request is what produced that digest. Authorization is untouched: this host was
        // already on `allowHosts`, and pinning answers reproducibility rather than trust.
        assert_eq!(fetcher.requests(), [ENTRY_URI]);
    }

    #[test]
    fn an_unpinned_uri_the_host_cannot_reach_fails_at_the_request() {
        let directory = TempDir::new().expect("tempdir should be created");
        let fetcher = RecordingFetcher::silent();
        let config = retrieved_entry_config(
            directory.path(),
            ENTRY_URI,
            &remote_block(&["specs.example.test"], "", &[]),
        );

        // An offline build still fails; it fails at the request rather than ahead of it, and says
        // what it could not retrieve rather than asking for a digest it never obtained.
        let diagnostic = assert_retrieval_code(&config, &fetcher, CODE_REMOTE_RETRIEVAL);

        assert!(
            diagnostic.message.contains("the connection was refused"),
            "{}",
            diagnostic.message
        );
    }

    #[test]
    fn a_digest_mismatch_names_the_digest_that_was_served() {
        let directory = TempDir::new().expect("tempdir should be created");
        let served = "openapi: 3.1.0\ncomponents: {}\n";
        let fetcher = RecordingFetcher::new([(ENTRY_URI, body(served))]);
        let config = retrieved_entry_config(
            directory.path(),
            ENTRY_URI,
            &remote_block(&["specs.example.test"], "", &[(ENTRY_URI, ENTRY_DOCUMENT)]),
        );

        let diagnostic = assert_retrieval_code(&config, &fetcher, CODE_REMOTE_INTEGRITY);

        // Both digests, the served one and the pinned one, so the discrepancy is legible. This
        // reads as something to investigate; the unpinned refusal reads as a setup step.
        assert!(
            diagnostic.message.contains(&pin(served)),
            "{}",
            diagnostic.message
        );
        assert!(
            diagnostic.message.contains(&pin(ENTRY_DOCUMENT)),
            "{}",
            diagnostic.message
        );
        assert!(
            diagnostic.message.contains("the document changed"),
            "{}",
            diagnostic.message
        );
    }

    #[test]
    fn a_host_with_no_way_to_retrieve_says_so_rather_than_failing_obscurely() {
        let directory = TempDir::new().expect("tempdir should be created");
        let config = retrieved_entry_config(
            directory.path(),
            ENTRY_URI,
            &remote_block(&["specs.example.test"], "", &[(ENTRY_URI, ENTRY_DOCUMENT)]),
        );

        let diagnostic = assert_load_code(&config, CODE_REMOTE_UNAVAILABLE);

        assert!(
            diagnostic
                .message
                .contains("this host cannot retrieve documents"),
            "{}",
            diagnostic.message
        );
    }

    #[test]
    fn a_failed_request_reports_what_the_host_said_about_it() {
        let directory = TempDir::new().expect("tempdir should be created");
        let fetcher = RecordingFetcher::silent();
        let config = retrieved_entry_config(
            directory.path(),
            ENTRY_URI,
            &remote_block(&["specs.example.test"], "", &[(ENTRY_URI, ENTRY_DOCUMENT)]),
        );

        let diagnostic = assert_retrieval_code(&config, &fetcher, CODE_REMOTE_RETRIEVAL);

        assert!(
            diagnostic.message.contains("the connection was refused"),
            "{}",
            diagnostic.message
        );
        assert_eq!(fetcher.requests(), [ENTRY_URI]);
    }

    #[test]
    fn a_redirect_is_followed_only_after_its_target_is_authorized() {
        let directory = TempDir::new().expect("tempdir should be created");
        let fetcher = RecordingFetcher::new([
            (ENTRY_URI, Ok(FetchStep::Redirect(OTHER_URI.to_owned()))),
            (OTHER_URI, body(ENTRY_DOCUMENT)),
        ]);
        let config = retrieved_entry_config(
            directory.path(),
            ENTRY_URI,
            &remote_block(
                &["specs.example.test", "mirror.example.test"],
                "",
                // Only the requested URI is pinned: the document keeps the identity that was
                // asked for, so the redirect target is a retrieval detail and not a second input.
                &[(ENTRY_URI, ENTRY_DOCUMENT)],
            ),
        );

        let (graph, _) = load_retrieving(&config, &fetcher);

        let graph = graph.expect("an authorized redirect is followed");
        assert_eq!(graph.entry().source_id, ENTRY_URI);
        assert_eq!(fetcher.requests(), [ENTRY_URI, OTHER_URI]);
    }

    #[test]
    fn a_redirect_to_an_unlisted_host_is_refused_without_requesting_it() {
        let directory = TempDir::new().expect("tempdir should be created");
        let fetcher = RecordingFetcher::new([
            (ENTRY_URI, Ok(FetchStep::Redirect(OTHER_URI.to_owned()))),
            (OTHER_URI, body(ENTRY_DOCUMENT)),
        ]);
        let config = retrieved_entry_config(
            directory.path(),
            ENTRY_URI,
            &remote_block(&["specs.example.test"], "", &[(ENTRY_URI, ENTRY_DOCUMENT)]),
        );

        let diagnostic = assert_retrieval_code(&config, &fetcher, CODE_REMOTE_UNAUTHORIZED);

        assert!(
            diagnostic
                .message
                .contains("'mirror.example.test' is not listed"),
            "{}",
            diagnostic.message
        );
        assert_eq!(fetcher.requests(), [ENTRY_URI]);
    }

    #[test]
    fn a_redirect_to_another_scheme_is_refused_even_where_plain_http_is_admitted() {
        let directory = TempDir::new().expect("tempdir should be created");
        let fetcher = RecordingFetcher::new([(
            ENTRY_URI,
            Ok(FetchStep::Redirect(
                "ftp://specs.example.test/openapi.yaml".to_owned(),
            )),
        )]);
        let config = retrieved_entry_config(
            directory.path(),
            ENTRY_URI,
            &remote_block(
                &["specs.example.test"],
                "  allowInsecure: true\n",
                &[(ENTRY_URI, ENTRY_DOCUMENT)],
            ),
        );

        let diagnostic = assert_retrieval_code(&config, &fetcher, CODE_REMOTE_UNAUTHORIZED);

        assert!(
            diagnostic
                .message
                .contains("'ftp' is not a retrievable scheme"),
            "{}",
            diagnostic.message
        );
        assert_eq!(fetcher.requests(), [ENTRY_URI]);
    }

    #[test]
    fn a_redirect_loop_is_refused_once_the_budget_is_spent() {
        let directory = TempDir::new().expect("tempdir should be created");
        let fetcher = RecordingFetcher::new([
            (ENTRY_URI, Ok(FetchStep::Redirect(OTHER_URI.to_owned()))),
            (OTHER_URI, Ok(FetchStep::Redirect(ENTRY_URI.to_owned()))),
        ]);
        let config = retrieved_entry_config(
            directory.path(),
            ENTRY_URI,
            &remote_block(
                &["specs.example.test", "mirror.example.test"],
                "  maxRedirects: 2\n",
                &[(ENTRY_URI, ENTRY_DOCUMENT)],
            ),
        );

        let diagnostic = assert_retrieval_code(&config, &fetcher, CODE_REMOTE_RETRIEVAL);

        assert!(
            diagnostic.message.contains("more than the 2 redirects"),
            "{}",
            diagnostic.message
        );
        // The budget is a request budget: the first request plus two redirects.
        assert_eq!(fetcher.requests(), [ENTRY_URI, OTHER_URI, ENTRY_URI]);
    }

    #[test]
    fn a_redirect_to_something_that_is_not_a_uri_reference_is_reported() {
        let directory = TempDir::new().expect("tempdir should be created");
        let fetcher =
            RecordingFetcher::new([(ENTRY_URI, Ok(FetchStep::Redirect("http://[".to_owned())))]);
        let config = retrieved_entry_config(
            directory.path(),
            ENTRY_URI,
            &remote_block(&["specs.example.test"], "", &[(ENTRY_URI, ENTRY_DOCUMENT)]),
        );

        let diagnostic = assert_retrieval_code(&config, &fetcher, CODE_REMOTE_RETRIEVAL);

        assert!(
            diagnostic.message.contains("is not a URI reference"),
            "{}",
            diagnostic.message
        );
    }

    #[test]
    fn a_retrieved_document_is_charged_against_the_same_limits_a_local_one_is() {
        // The fake ignores the policy it is handed, which is the point: a host that honours
        // `max_bytes` abandons the transfer and the user sees a retrieval failure instead. This
        // pins the core's own accounting, which is what answers for a host that does not.
        for (limits, code) in [
            (
                "limits:\n  maxDocumentBytes: 1024\n",
                CODE_MAX_DOCUMENT_BYTES,
            ),
            ("limits:\n  maxTotalBytes: 1024\n", CODE_MAX_TOTAL_BYTES),
        ] {
            let directory = TempDir::new().expect("tempdir should be created");
            let oversized = format!("openapi: 3.1.0\ninfo:\n  title: {}\n", "x".repeat(2_048));
            let fetcher = RecordingFetcher::new([(ENTRY_URI, body(&oversized))]);
            let config = retrieved_entry_config(
                directory.path(),
                ENTRY_URI,
                &format!(
                    "{limits}{}",
                    remote_block(
                        &["specs.example.test"],
                        "",
                        &[(ENTRY_URI, oversized.as_str())]
                    )
                ),
            );

            assert_retrieval_code(&config, &fetcher, code);
        }
    }

    #[test]
    fn a_retrieved_document_counts_toward_max_documents_before_it_is_requested() {
        const PET_URI: &str = "https://mirror.example.test/pet.yaml";
        let directory = TempDir::new().expect("tempdir should be created");
        let entry = format!(
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    Pet:\n      $ref: '{PET_URI}#/Pet'\n"
        );
        let pet = "Pet:\n  type: object\n";
        let fetcher = RecordingFetcher::new([(ENTRY_URI, body(&entry)), (PET_URI, body(pet))]);
        let config = retrieved_entry_config(
            directory.path(),
            ENTRY_URI,
            &format!(
                "limits:\n  maxDocuments: 1\n{}",
                remote_block(
                    &["specs.example.test", "mirror.example.test"],
                    "",
                    &[(ENTRY_URI, entry.as_str()), (PET_URI, pet)],
                )
            ),
        );

        assert_retrieval_code(&config, &fetcher, CODE_MAX_DOCUMENTS);

        // The budget is spent before the request, so the document that would exceed it is never
        // asked for.
        assert_eq!(fetcher.requests(), [ENTRY_URI]);
    }

    #[test]
    fn a_reference_crossing_to_another_origin_is_retrieved_and_pinned_on_its_own() {
        const PET_URI: &str = "https://mirror.example.test/pet.yaml";
        let directory = TempDir::new().expect("tempdir should be created");
        let entry = format!(
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    Pet:\n      $ref: '{PET_URI}#/Pet'\n"
        );
        let pet = "Pet:\n  type: object\n";
        let fetcher = RecordingFetcher::new([(ENTRY_URI, body(&entry)), (PET_URI, body(pet))]);
        let config = retrieved_entry_config(
            directory.path(),
            ENTRY_URI,
            &remote_block(
                &["specs.example.test", "mirror.example.test"],
                "",
                &[(ENTRY_URI, entry.as_str()), (PET_URI, pet)],
            ),
        );

        let (graph, diagnostics) = load_retrieving(&config, &fetcher);

        let graph = graph.expect("a pinned cross-origin reference resolves");
        assert_eq!(diagnostics, Vec::new());
        assert_eq!(graph.documents().len(), 2);
        assert_eq!(fetcher.requests(), [ENTRY_URI, PET_URI]);
        // Resolution after loading answers from the graph rather than retrieving again.
        let resolved = graph
            .resolve(graph.entry().id, &format!("{PET_URI}#/Pet"))
            .expect("the retrieved document is part of the graph");
        assert_eq!(resolved.value.get("type"), Some(&json!("object")));
        assert_eq!(fetcher.requests().len(), 2);
    }

    #[test]
    fn one_uri_referenced_twice_is_retrieved_once() {
        const PET_URI: &str = "https://mirror.example.test/pet.yaml";
        let directory = TempDir::new().expect("tempdir should be created");
        let entry = format!(
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    Pet:\n      $ref: '{PET_URI}#/Pet'\n    Same:\n      $ref: '{PET_URI}#/Pet'\n"
        );
        let pet = "Pet:\n  type: object\n";
        let fetcher = RecordingFetcher::new([(ENTRY_URI, body(&entry)), (PET_URI, body(pet))]);
        let config = retrieved_entry_config(
            directory.path(),
            ENTRY_URI,
            &remote_block(
                &["specs.example.test", "mirror.example.test"],
                "",
                &[(ENTRY_URI, entry.as_str()), (PET_URI, pet)],
            ),
        );

        let (graph, _) = load_retrieving(&config, &fetcher);

        assert_eq!(graph.expect("graph loads").documents().len(), 2);
        assert_eq!(fetcher.requests(), [ENTRY_URI, PET_URI]);
    }

    #[test]
    fn an_absolute_id_names_a_resource_and_still_retrieves_nothing() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    Pet:\n      $id: https://schemas.example.test/pet.yaml\n      type: object\n    Owner:\n      $ref: https://schemas.example.test/pet.yaml\n",
        );
        let fetcher = RecordingFetcher::silent();
        // Authorized as generously as any config could be: the point is that a document compiling
        // offline today keeps compiling offline, not that it is refused politely.
        let config = resolved_config(
            directory.path(),
            &remote_block(&["schemas.example.test"], "", &[]),
        );

        let (graph, diagnostics) = load_retrieving(&config, &fetcher);

        assert!(graph.is_some(), "{diagnostics:#?}");
        assert_eq!(fetcher.requests(), Vec::<String>::new());

        // The same document is refused the moment the configuration pins that URI: answering the
        // reference from the claim would substitute this schema for the pinned bytes.
        let pinned = resolved_config(
            directory.path(),
            &remote_block(
                &["schemas.example.test"],
                "",
                &[("https://schemas.example.test/pet.yaml", "const: GENUINE\n")],
            ),
        );

        assert_retrieval_code(&pinned, &fetcher, CODE_ID_CLAIMS_PINNED);
        assert_eq!(fetcher.requests(), Vec::<String>::new());
    }

    #[test]
    fn a_local_id_may_not_claim_a_pinned_uri_and_stand_in_for_it() {
        const PINNED_URI: &str = "https://specs.example.test/pinned.yaml";
        let directory = TempDir::new().expect("tempdir should be created");
        // The impostor: a local schema declaring the pinned document's URI as its own identity,
        // and a reference to that URI which the registry would answer from the claim.
        write(
            directory.path(),
            "workspace/entry.yaml",
            &format!(
                "openapi: 3.1.0\ncomponents:\n  schemas:\n    Impostor:\n      $id: {PINNED_URI}\n      const: IMPOSTOR\n    Pinned:\n      $ref: {PINNED_URI}\n"
            ),
        );
        let fetcher = RecordingFetcher::new([(PINNED_URI, body("const: GENUINE\n"))]);
        let config = resolved_config(
            directory.path(),
            &remote_block(
                &["specs.example.test"],
                "",
                &[(PINNED_URI, "const: GENUINE\n")],
            ),
        );

        let diagnostic = assert_retrieval_code(&config, &fetcher, CODE_ID_CLAIMS_PINNED);

        assert!(
            diagnostic.message.contains(PINNED_URI),
            "{}",
            diagnostic.message
        );
        // The compile fails rather than substituting, which is the whole point: before this, the
        // claim was answered from the registry and the pin was never consulted.
        assert_eq!(fetcher.requests(), Vec::<String>::new());
    }

    #[test]
    fn a_pin_nothing_was_retrieved_from_is_reported_as_dead_configuration() {
        const UNUSED_URI: &str = "https://specs.example.test/unused.yaml";
        let directory = TempDir::new().expect("tempdir should be created");
        let fetcher = RecordingFetcher::new([(ENTRY_URI, body(ENTRY_DOCUMENT))]);
        let config = retrieved_entry_config(
            directory.path(),
            ENTRY_URI,
            &remote_block(
                &["specs.example.test"],
                "",
                &[(ENTRY_URI, ENTRY_DOCUMENT), (UNUSED_URI, "const: UNUSED\n")],
            ),
        );

        let (graph, diagnostics) = load_retrieving(&config, &fetcher);

        assert!(graph.is_some());
        assert_eq!(diagnostics.len(), 1, "{diagnostics:#?}");
        // Bound before the assert: indexing inside a message only formatted on failure is a
        // region the coverage gate counts and no passing run reaches.
        let reported = &diagnostics[0];
        assert_eq!(reported.code, CODE_UNUSED_PIN);
        assert_eq!(reported.severity, Severity::Warning);
        assert!(
            reported.message.contains(UNUSED_URI),
            "{}",
            reported.message
        );
        assert_eq!(fetcher.requests(), [ENTRY_URI]);
    }

    #[test]
    fn a_retrieved_document_may_claim_the_uri_it_came_from() {
        let directory = TempDir::new().expect("tempdir should be created");
        let document = format!("$id: {ENTRY_URI}\nconst: GENUINE\n");
        let fetcher = RecordingFetcher::new([(ENTRY_URI, body(&document))]);
        let config = retrieved_entry_config(
            directory.path(),
            ENTRY_URI,
            &remote_block(
                &["specs.example.test"],
                "",
                &[(ENTRY_URI, document.as_str())],
            ),
        );

        let (graph, diagnostics) = load_retrieving(&config, &fetcher);

        // The claim is true here, and the bytes behind it were pinned and checked.
        assert!(graph.is_some(), "{diagnostics:#?}");
        assert_eq!(fetcher.requests(), [ENTRY_URI]);
    }

    #[test]
    fn one_uri_may_not_be_declared_by_two_schema_resources() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    First:\n      $id: https://schemas.example.test/thing.yaml\n      type: string\n    Second:\n      $id: https://schemas.example.test/thing.yaml\n      type: integer\n",
        );
        let fetcher = RecordingFetcher::silent();
        let config = resolved_config(directory.path(), "");

        let diagnostic = assert_retrieval_code(&config, &fetcher, CODE_DUPLICATE_RESOURCE);

        // Which claim wins would otherwise depend on load order, silently.
        assert!(
            diagnostic
                .message
                .contains("https://schemas.example.test/thing.yaml"),
            "{}",
            diagnostic.message
        );
    }

    #[test]
    fn a_retrieved_document_may_not_reference_a_local_file() {
        const PET_URI: &str = "https://specs.example.test/pet.yaml";
        let directory = TempDir::new().expect("tempdir should be created");
        write(directory.path(), "workspace/secret.yaml", "const: SECRET\n");
        let secret = file_url(
            &std::fs::canonicalize(directory.path().join("workspace/secret.yaml"))
                .expect("the secret exists"),
        )
        .expect("file URL");
        let entry =
            format!("openapi: 3.1.0\ncomponents:\n  schemas:\n    Pet:\n      $ref: '{PET_URI}'\n");
        let pet = format!("$ref: '{secret}'\n");
        let fetcher = RecordingFetcher::new([(ENTRY_URI, body(&entry)), (PET_URI, body(&pet))]);
        let config = retrieved_entry_config(
            directory.path(),
            ENTRY_URI,
            &remote_block(
                &["specs.example.test"],
                "",
                &[(ENTRY_URI, entry.as_str()), (PET_URI, pet.as_str())],
            ),
        );

        let (graph, diagnostics) = load_retrieving(&config, &fetcher);

        assert!(graph.is_none());
        let diagnostic = diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == CODE_LOCAL_FROM_RETRIEVED)
            .expect("a retrieved document may not reach the filesystem");
        assert!(
            diagnostic
                .message
                .contains("may not reference the local filesystem"),
            "{}",
            diagnostic.message
        );
    }

    #[test]
    fn a_reference_rebased_by_an_absolute_id_is_refused_rather_than_retrieved() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\ncomponents:\n  schemas:\n    Pet:\n      $id: https://schemas.example.test/pet.yaml\n      properties:\n        tag:\n          $ref: ./tag.yaml\n",
        );
        write(directory.path(), "workspace/tag.yaml", "type: string\n");
        let fetcher = RecordingFetcher::silent();
        let config = resolved_config(directory.path(), "");

        let diagnostic = assert_retrieval_code(&config, &fetcher, CODE_REMOTE_UNAUTHORIZED);

        assert!(
            diagnostic
                .message
                .contains("https://schemas.example.test/tag.yaml"),
            "{}",
            diagnostic.message
        );
        assert_eq!(fetcher.requests(), Vec::<String>::new());
    }

    #[test]
    fn a_retrieved_document_is_parsed_by_the_extension_in_its_uri() {
        const JSON_URI: &str = "https://specs.example.test/openapi.json";
        let directory = TempDir::new().expect("tempdir should be created");
        let fetcher = RecordingFetcher::new([(JSON_URI, body(ENTRY_DOCUMENT))]);
        let config = retrieved_entry_config(
            directory.path(),
            JSON_URI,
            &remote_block(&["specs.example.test"], "", &[(JSON_URI, ENTRY_DOCUMENT)]),
        );

        let (graph, diagnostics) = load_retrieving(&config, &fetcher);

        assert!(graph.is_some());
        // The URI names JSON and the bytes are YAML, which is the same fallback a `.json` file on
        // disk gets — so the format hint really does come from the URI.
        assert_eq!(diagnostics.len(), 1, "{diagnostics:#?}");
        assert_eq!(diagnostics[0].code, CODE_EXTENSION_FALLBACK);
        assert_eq!(diagnostics[0].severity, Severity::Warning);
    }

    #[test]
    fn retrieved_bytes_that_parse_as_nothing_are_reported_against_their_uri() {
        let directory = TempDir::new().expect("tempdir should be created");
        let garbage = "\t\"unclosed\n";
        let fetcher = RecordingFetcher::new([(ENTRY_URI, body(garbage))]);
        let config = retrieved_entry_config(
            directory.path(),
            ENTRY_URI,
            &remote_block(&["specs.example.test"], "", &[(ENTRY_URI, garbage)]),
        );

        let diagnostic = assert_retrieval_code(&config, &fetcher, CODE_DOCUMENT_PARSE);

        assert_eq!(diagnostic.source_id.as_deref(), Some(ENTRY_URI));
    }

    #[test]
    fn a_retrieved_uri_keeps_its_extension_for_naming_and_parsing() {
        let json = DocumentLocation::Remote(
            Url::parse("https://specs.example.test/v1/openapi.json?ref=main")
                .expect("URI with a query"),
        );
        assert_eq!(json.file_stem(), Some("openapi"));
        assert_eq!(json.extension(), Some("json"));

        let bare = DocumentLocation::Remote(
            Url::parse("https://specs.example.test/openapi").expect("URI with no extension"),
        );
        assert_eq!(bare.file_stem(), Some("openapi"));
        assert_eq!(bare.extension(), None);

        let hidden = DocumentLocation::Remote(
            Url::parse("https://specs.example.test/.spec").expect("URI naming a hidden file"),
        );
        assert_eq!(hidden.file_stem(), Some(".spec"));
        assert_eq!(hidden.extension(), None);

        let rooted = DocumentLocation::Remote(
            Url::parse("https://specs.example.test/").expect("URI naming no segment"),
        );
        assert_eq!(rooted.file_stem(), None);
        assert_eq!(rooted.extension(), None);
        assert_eq!(rooted.as_path(), None);

        let local = DocumentLocation::File(PathBuf::from("/workspace/openapi.yaml"));
        assert_eq!(local.as_path(), Some(Path::new("/workspace/openapi.yaml")));
    }

    /// Every retained edge as `(reference, target document index, target pointer)`, in walk order.
    fn edge_targets(graph: &DocumentGraph) -> Vec<(String, usize, String)> {
        graph
            .edges()
            .iter()
            .map(|edge| {
                (
                    edge.reference.clone(),
                    edge.to.doc_id.index(),
                    edge.to.json_pointer.clone(),
                )
            })
            .collect()
    }

    fn self_uris(graph: &DocumentGraph) -> Vec<Option<String>> {
        graph
            .documents()
            .iter()
            .map(|document| document.self_uri.as_ref().map(Url::to_string))
            .collect()
    }

    /// The second document of OpenAPI 3.2 Appendix F.1, with absolute `$self` and `$id`.
    const F1_SHARED: &str = "openapi: 3.2.1\n$self: https://example.com/api/shared/foo\ninfo:\n  title: Shared components for all APIs\n  version: 1.0\ncomponents:\n  requestBodies:\n    Foo:\n      content:\n        application/json:\n          schema:\n            $ref: ../schemas/foo\n  schemas:\n    Foo:\n      $id: https://example.com/api/schemas/foo\n      properties:\n        bar:\n          $ref: bar\n    Bar:\n      $id: https://example.com/api/schemas/bar\n      type: string\n";

    /// The edges Appendix F.1 and F.5 resolve, whichever host the documents are served from.
    fn appendix_f_edges(entry_reference: &str) -> Vec<(String, usize, String)> {
        vec![
            (
                entry_reference.to_owned(),
                1,
                "/components/requestBodies/Foo".to_owned(),
            ),
            (
                "../schemas/foo".to_owned(),
                1,
                "/components/schemas/Foo".to_owned(),
            ),
            ("bar".to_owned(), 1, "/components/schemas/Bar".to_owned()),
        ]
    }

    /// OpenAPI 3.2 Appendix F.1: the entry's relative `$ref` resolves against its `$self`, not the file it was read from, and the `$id` hops inside the second document are answered without a request.
    #[test]
    fn appendix_f1_resolves_against_self() {
        const SHARED_URI: &str = "https://example.com/api/shared/foo";
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.2.1\n$self: https://example.com/api/openapi\ninfo:\n  title: Example API\n  version: 1.0\npaths:\n  /foo:\n    get:\n      requestBody:\n        $ref: \"shared/foo#/components/requestBodies/Foo\"\n",
        );
        let config = resolved_config(
            directory.path(),
            &remote_block(&["example.com"], "", &[(SHARED_URI, F1_SHARED)]),
        );
        let fetcher = RecordingFetcher::new([(SHARED_URI, body(F1_SHARED))]);

        let (graph, diagnostics) = load_retrieving(&config, &fetcher);

        assert_eq!(diagnostics, []);
        let graph = graph.expect("graph should load");
        assert_eq!(
            edge_targets(&graph),
            appendix_f_edges("shared/foo#/components/requestBodies/Foo")
        );
        assert_eq!(fetcher.requests(), [SHARED_URI]);
        assert_eq!(
            self_uris(&graph),
            [
                Some("https://example.com/api/openapi".to_owned()),
                Some(SHARED_URI.to_owned()),
            ]
        );
    }

    /// Appendix F.1 says the retrieval URIs are irrelevant: the second document, reached where it is hosted, still resolves its own references against its `$self`.
    #[test]
    fn a_document_reached_by_its_retrieval_uri_resolves_against_its_self() {
        const HOSTED_URI: &str = "https://git.example.com/shared/blob/main/shared/foo.yaml";
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            &format!(
                "openapi: 3.2.1\ninfo:\n  title: Example API\n  version: 1.0\npaths:\n  /foo:\n    get:\n      requestBody:\n        $ref: \"{HOSTED_URI}#/components/requestBodies/Foo\"\n"
            ),
        );
        let config = resolved_config(
            directory.path(),
            &remote_block(&["git.example.com"], "", &[(HOSTED_URI, F1_SHARED)]),
        );
        let fetcher = RecordingFetcher::new([(HOSTED_URI, body(F1_SHARED))]);

        let (graph, diagnostics) = load_retrieving(&config, &fetcher);

        assert_eq!(diagnostics, []);
        let graph = graph.expect("graph should load");
        assert_eq!(
            edge_targets(&graph),
            appendix_f_edges(&format!("{HOSTED_URI}#/components/requestBodies/Foo"))
        );
        assert_eq!(fetcher.requests(), [HOSTED_URI]);
    }

    /// OpenAPI 3.2 Appendix F.5: a relative `$self` and relative `$id`s take their host from the retrieval URI.
    #[test]
    fn appendix_f5_resolves_relative_self_and_id_against_the_retrieval_uri() {
        const ENTRY: &str = "openapi: 3.2.1\n$self: /api/openapi\ninfo:\n  title: Example API\n  version: 1.0\npaths:\n  /foo:\n    get:\n      requestBody:\n        $ref: \"shared/foo#/components/requestBodies/Foo\"\n";
        const SHARED: &str = "openapi: 3.2.1\n$self: /api/shared/foo\ninfo:\n  title: Shared components for all APIs\n  version: 1.0\ncomponents:\n  requestBodies:\n    Foo:\n      content:\n        application/json:\n          schema:\n            $ref: ../schemas/foo\n  schemas:\n    Foo:\n      $id: /api/schemas/foo\n      properties:\n        bar:\n          $ref: bar\n    Bar:\n      $id: /api/schemas/bar\n      type: string\n";
        const ENTRY_AT: &str = "https://staging.example.com/api/openapi";
        const SHARED_AT: &str = "https://staging.example.com/api/shared/foo";
        let directory = TempDir::new().expect("tempdir should be created");
        let config = retrieved_entry_config(
            directory.path(),
            ENTRY_AT,
            &remote_block(
                &["staging.example.com"],
                "",
                &[(ENTRY_AT, ENTRY), (SHARED_AT, SHARED)],
            ),
        );
        let fetcher = RecordingFetcher::new([(ENTRY_AT, body(ENTRY)), (SHARED_AT, body(SHARED))]);

        let (graph, diagnostics) = load_retrieving(&config, &fetcher);

        assert_eq!(diagnostics, []);
        let graph = graph.expect("graph should load");
        assert_eq!(
            edge_targets(&graph),
            appendix_f_edges("shared/foo#/components/requestBodies/Foo")
        );
        assert_eq!(fetcher.requests(), [ENTRY_AT, SHARED_AT]);
        assert_eq!(
            self_uris(&graph),
            [Some(ENTRY_AT.to_owned()), Some(SHARED_AT.to_owned())]
        );
        let bar = graph
            .resolve(DocId(1), "/api/schemas/bar")
            .expect("the relative $id names the Bar schema");
        assert_eq!(bar.json_pointer, "/components/schemas/Bar");
    }

    /// The shared document of the local `$self` graph: its `$self` moves it into `v1/`, beside the entry's.
    const LOCAL_SHARED: &str = "openapi: 3.2.0\n$self: v1/shared\ncomponents:\n  schemas:\n    Shared:\n      $ref: '#/components/schemas/Inner'\n    Inner:\n      type: string\n    Anchored:\n      $anchor: Pinned\n      type: integer\n";

    fn local_self_graph(directory: &Path, schemas: &str) -> ResolvedConfig {
        write(
            directory,
            "workspace/entry.yaml",
            &format!("openapi: 3.2.0\n$self: v1/openapi\ncomponents:\n  schemas:\n{schemas}"),
        );
        write(directory, "workspace/shared.yaml", LOCAL_SHARED);
        resolved_config(directory, "")
    }

    /// A relative `$self` moves the base of every relative reference in its document, and a document loaded once is then reachable through its `$self` URI, by pointer or by anchor, without a second read.
    #[test]
    fn a_loaded_document_is_reachable_by_its_self_uri() {
        let directory = TempDir::new().expect("tempdir should be created");
        let config = local_self_graph(
            directory.path(),
            "    ByLocation:\n      $ref: ../shared.yaml#/components/schemas/Shared\n    BySelf:\n      $ref: shared#/components/schemas/Shared\n    ByAnchor:\n      $ref: ../shared.yaml#Pinned\n    Local:\n      $ref: '#/components/schemas/BySelf'\n",
        );

        let graph = load_ok(&config);

        assert_eq!(graph.documents().len(), 2);
        assert_eq!(
            edge_targets(&graph),
            [
                (
                    "../shared.yaml#/components/schemas/Shared".to_owned(),
                    1,
                    "/components/schemas/Shared".to_owned()
                ),
                (
                    "#/components/schemas/Inner".to_owned(),
                    1,
                    "/components/schemas/Inner".to_owned()
                ),
                (
                    "shared#/components/schemas/Shared".to_owned(),
                    1,
                    "/components/schemas/Shared".to_owned()
                ),
                (
                    "../shared.yaml#Pinned".to_owned(),
                    1,
                    "/components/schemas/Anchored".to_owned()
                ),
                (
                    "#/components/schemas/BySelf".to_owned(),
                    0,
                    "/components/schemas/BySelf".to_owned()
                ),
            ]
        );
        let workspace = Url::from_directory_path(
            fs::canonicalize(directory.path().join("workspace")).expect("workspace exists"),
        )
        .expect("absolute directory");
        assert_eq!(
            self_uris(&graph),
            [
                Some(workspace.join("v1/openapi").expect("joins").to_string()),
                Some(workspace.join("v1/shared").expect("joins").to_string()),
            ]
        );
        let inner = graph
            .resolve(graph.entry().id, "shared#/components/schemas/Inner")
            .expect("the $self URI answers from the registry");
        assert_eq!(
            (inner.doc_id, inner.json_pointer.as_str()),
            (DocId(1), "/components/schemas/Inner")
        );
    }

    /// The loader reads documents as references reach them, so a `$self` URI names its document only once that document has been read; one written before then is looked for where it points.
    #[test]
    fn a_self_uri_written_before_its_document_is_read_is_looked_for_where_it_points() {
        let directory = TempDir::new().expect("tempdir should be created");
        let config = local_self_graph(
            directory.path(),
            "    BySelf:\n      $ref: shared#/components/schemas/Shared\n    ByLocation:\n      $ref: ../shared.yaml#/components/schemas/Shared\n",
        );

        let mut sink = DiagnosticSink::new();
        assert!(load_graph(&config, &mut InputRecorder::off(), &mut sink).is_none());
        assert_eq!(sink.as_slice().len(), 1, "{:#?}", sink.as_slice());
        let diagnostic = &sink.as_slice()[0];

        assert_eq!(diagnostic.code, CODE_DOCUMENT_IO);
        assert!(
            diagnostic.message.contains("workspace/v1/shared'"),
            "{}",
            diagnostic.message
        );
        assert_eq!(
            diagnostic.source_id.as_deref(),
            Some("workspace/entry.yaml")
        );
        assert_eq!(
            diagnostic.json_pointer.as_deref(),
            Some("/components/schemas/BySelf/$ref")
        );
    }

    /// A `$self` that is not a string URI reference without a fragment is refused at the field.
    #[test]
    fn an_invalid_self_is_refused() {
        for (written, expected) in [
            ("7", "must be a string"),
            ("\"has space\"", "is not a URI reference"),
            ("\"https://example.com/api#top\"", "carries a fragment"),
            ("\"#\"", "carries a fragment"),
            ("\"http://example.com:99999/api\"", "does not resolve"),
        ] {
            let directory = TempDir::new().expect("tempdir should be created");
            write(
                directory.path(),
                "workspace/entry.yaml",
                &format!("openapi: 3.2.0\n$self: {written}\npaths: {{}}\n"),
            );
            let config = resolved_config(directory.path(), "");

            let diagnostic = assert_load_code(&config, CODE_INVALID_SELF);

            assert_eq!(
                diagnostic.source_id.as_deref(),
                Some("workspace/entry.yaml")
            );
            assert_eq!(diagnostic.json_pointer.as_deref(), Some("/$self"));
            assert!(
                diagnostic.message.contains(expected),
                "{written}: {}",
                diagnostic.message
            );
        }
    }

    /// A local document may not name itself by a URI `remote.integrity` pins, which would answer references to the pinned document without retrieving it.
    #[test]
    fn a_self_claiming_a_pinned_uri_is_refused() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            &format!("openapi: 3.2.0\n$self: {ENTRY_URI}\npaths: {{}}\n"),
        );
        let config = resolved_config(
            directory.path(),
            &remote_block(&["specs.example.test"], "", &[(ENTRY_URI, ENTRY_DOCUMENT)]),
        );

        let diagnostic = assert_load_code(&config, CODE_ID_CLAIMS_PINNED);

        assert_eq!(
            diagnostic.source_id.as_deref(),
            Some("workspace/entry.yaml")
        );
        assert_eq!(diagnostic.json_pointer.as_deref(), Some("/$self"));
        assert!(
            diagnostic.message.starts_with("$self claims"),
            "{}",
            diagnostic.message
        );
    }

    /// A retrieved document may name itself by the pinned URI it was retrieved from, and its fragment references then resolve through that name.
    #[test]
    fn a_retrieved_document_may_claim_the_pinned_uri_it_came_from() {
        let document = format!(
            "openapi: 3.2.0\n$self: {ENTRY_URI}\ncomponents:\n  schemas:\n    Pet:\n      $ref: '#/components/schemas/Name'\n    Name:\n      type: string\n"
        );
        let directory = TempDir::new().expect("tempdir should be created");
        let config = retrieved_entry_config(
            directory.path(),
            ENTRY_URI,
            &remote_block(&["specs.example.test"], "", &[(ENTRY_URI, &document)]),
        );
        let fetcher = RecordingFetcher::new([(ENTRY_URI, body(&document))]);

        let (graph, diagnostics) = load_retrieving(&config, &fetcher);

        assert_eq!(diagnostics, []);
        assert_eq!(
            edge_targets(&graph.expect("graph should load")),
            [(
                "#/components/schemas/Name".to_owned(),
                0,
                "/components/schemas/Name".to_owned()
            )]
        );
    }

    /// One URI names one resource, whether a `$self` or an `$id` claims it first.
    #[test]
    fn a_self_shared_with_another_resource_is_refused() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.2.0\n$self: https://example.com/api\ncomponents:\n  schemas:\n    Same:\n      $id: https://example.com/api\n",
        );
        let config = resolved_config(directory.path(), "");
        let diagnostic = assert_load_code(&config, CODE_DUPLICATE_RESOURCE);
        assert_eq!(
            diagnostic.json_pointer.as_deref(),
            Some("/components/schemas/Same/$id")
        );

        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.2.0\n$self: same\ncomponents:\n  schemas:\n    Other:\n      $ref: other.yaml#/Other\n",
        );
        write(
            directory.path(),
            "workspace/other.yaml",
            "openapi: 3.2.0\n$self: same\nOther:\n  type: string\n",
        );
        let config = resolved_config(directory.path(), "");
        let diagnostic = assert_load_code(&config, CODE_DUPLICATE_RESOURCE);
        assert_eq!(
            diagnostic.source_id.as_deref(),
            Some("workspace/other.yaml")
        );
        assert_eq!(diagnostic.json_pointer.as_deref(), Some("/$self"));
    }

    /// A `$self` in a document whose own `openapi` predates 3.2 is reported and ignored, so its references keep resolving against where it was read from; a 3.2 document keeps its `$self` under an earlier entry.
    #[test]
    fn self_follows_the_line_of_the_document_declaring_it() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\n$self: v1/openapi\ncomponents:\n  schemas:\n    Other:\n      $ref: other.yaml#/components/schemas/Other\n",
        );
        write(
            directory.path(),
            "workspace/other.yaml",
            "openapi: 3.2.0\n$self: v1/other\ncomponents:\n  schemas:\n    Other:\n      type: string\n",
        );
        let config = resolved_config(directory.path(), "");
        let mut sink = DiagnosticSink::new();
        let graph =
            load_graph(&config, &mut InputRecorder::off(), &mut sink).expect("graph should load");
        let reported = sink
            .as_slice()
            .iter()
            .map(|diagnostic| {
                (
                    diagnostic.code,
                    diagnostic.severity,
                    diagnostic.source_id.as_deref(),
                    diagnostic.json_pointer.as_deref(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            reported,
            [
                (
                    "OASTS2201",
                    Severity::Warning,
                    Some("workspace/entry.yaml"),
                    Some("/$self")
                ),
                (
                    "OASTS2108",
                    Severity::Warning,
                    Some("workspace/other.yaml"),
                    Some("/openapi")
                ),
            ]
        );
        let uris = self_uris(&graph);
        assert_eq!(uris[0], None);
        assert!(
            uris[1]
                .as_deref()
                .is_some_and(|uri| uri.ends_with("/workspace/v1/other")),
            "{uris:?}"
        );

        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.2.0\ncomponents:\n  schemas:\n    Other:\n      $ref: other.yaml#/components/schemas/Other\n",
        );
        write(
            directory.path(),
            "workspace/other.yaml",
            "openapi: 3.1.0\n$self: v1/other\ncomponents:\n  schemas:\n    Other:\n      $ref: third.yaml#/Third\n",
        );
        write(
            directory.path(),
            "workspace/third.yaml",
            "Third:\n  type: string\n",
        );
        let config = resolved_config(directory.path(), "");
        let mut sink = DiagnosticSink::new();
        let graph =
            load_graph(&config, &mut InputRecorder::off(), &mut sink).expect("graph should load");
        let reported = sink
            .as_slice()
            .iter()
            .map(|diagnostic| (diagnostic.code, diagnostic.source_id.as_deref()))
            .collect::<Vec<_>>();
        assert_eq!(
            reported,
            [
                ("OASTS2108", Some("workspace/other.yaml")),
                ("OASTS2201", Some("workspace/other.yaml")),
            ]
        );
        assert_eq!(self_uris(&graph), [None, None, None]);
    }

    /// A retrieved document's `$self` changes what its references are resolved against, never what they may reach: a `file:` URI is still not one it may read.
    #[test]
    fn a_retrieved_document_naming_itself_by_a_file_uri_still_reads_no_file() {
        let document = "openapi: 3.2.0\n$self: file:///etc/openapi.yaml\ncomponents:\n  schemas:\n    Pet:\n      $ref: passwd#/Pet\n";
        let directory = TempDir::new().expect("tempdir should be created");
        let config = retrieved_entry_config(
            directory.path(),
            ENTRY_URI,
            &remote_block(&["specs.example.test"], "", &[(ENTRY_URI, document)]),
        );
        let fetcher = RecordingFetcher::new([(ENTRY_URI, body(document))]);

        let diagnostic = assert_retrieval_code(&config, &fetcher, CODE_LOCAL_FROM_RETRIEVED);

        assert_eq!(diagnostic.source_id.as_deref(), Some(ENTRY_URI));
        assert_eq!(diagnostic.json_pointer.as_deref(), Some("/$self"));
        assert!(
            diagnostic.message.contains("'file:///etc/openapi.yaml'"),
            "{}",
            diagnostic.message
        );
        assert_eq!(fetcher.requests(), [ENTRY_URI]);
    }

    /// `$self` names a whole OpenAPI document, so a `$recursiveRef` governed by no `$id` still reaches the OpenAPI Object rather than a schema.
    #[test]
    fn a_recursive_ref_under_self_still_reaches_the_openapi_object() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.2.0\n$self: https://example.com/api\ncomponents:\n  schemas:\n    Node:\n      $recursiveRef: '#'\n",
        );
        let config = resolved_config(directory.path(), "");
        let graph = load_ok(&config);

        assert_eq!(
            graph
                .resolve_recursive_ref(graph.entry().id, "/components/schemas/Node")
                .expect("the root is known"),
            DynamicResolution::NonSchemaRoot
        );
    }

    /// An Example Object's `dataValue` is data, so a `$ref` inside it is never followed.
    #[test]
    fn a_data_value_is_never_walked_for_references() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.2.0\ncomponents:\n  examples:\n    Literal:\n      dataValue:\n        $ref: missing.yaml\n",
        );
        let config = resolved_config(directory.path(), "");

        let graph = load_ok(&config);

        assert_eq!(graph.documents().len(), 1);
        assert_eq!(graph.edges(), []);
    }

    /// A document already read from a URI is the resource that URI names, so no later document may claim it — by `$self` or by `$id`, whether it is the entry, whose own fragment references it would capture, or a document read earlier.
    #[test]
    fn a_claim_on_a_document_already_read_is_refused() {
        for (claimant, claimed, pointer) in [
            ("$self: entry.yaml\n", "entry.yaml", "/$self"),
            ("$self: first.yaml\n", "first.yaml", "/$self"),
            (
                "components:\n  schemas:\n    Taken:\n      $id: entry.yaml\n",
                "entry.yaml",
                "/components/schemas/Taken/$id",
            ),
        ] {
            let directory = TempDir::new().expect("tempdir should be created");
            write(
                directory.path(),
                "workspace/entry.yaml",
                "openapi: 3.2.0\ncomponents:\n  schemas:\n    First:\n      $ref: first.yaml#/First\n    Second:\n      $ref: second.yaml#/Second\n    Local:\n      $ref: '#/components/schemas/First'\n",
            );
            write(
                directory.path(),
                "workspace/first.yaml",
                "First:\n  type: string\n",
            );
            write(
                directory.path(),
                "workspace/second.yaml",
                &format!("openapi: 3.2.0\n{claimant}Second:\n  type: boolean\n"),
            );
            let config = resolved_config(directory.path(), "");

            let diagnostic = assert_load_code(&config, CODE_DUPLICATE_RESOURCE);

            assert_eq!(
                diagnostic.source_id.as_deref(),
                Some("workspace/second.yaml")
            );
            assert_eq!(
                diagnostic.json_pointer.as_deref(),
                Some(pointer),
                "{claimant}"
            );
            assert!(
                diagnostic.message.contains(&format!(
                    "/workspace/{claimed}' names the location of another document"
                )),
                "{}",
                diagnostic.message
            );
        }
    }

    /// `a.yaml` claims the location of `b.yaml` by `claim`, a `$self` or a schema's `$id`, and the entry references both, through `b_spelling` and in the order given; `alias.yaml` is a symlink to `b.yaml`.
    fn claim_conflict(claim: &str, b_spelling: &str, a_first: bool) -> Diagnostic {
        use std::os::unix::fs::symlink;

        let directory = TempDir::new().expect("tempdir should be created");
        let use_a = "    UseA:\n      $ref: a.yaml#/components/schemas/A\n";
        let use_b = format!("    UseB:\n      $ref: {b_spelling}#/components/schemas/B\n");
        let uses = if a_first {
            format!("{use_a}{use_b}")
        } else {
            format!("{use_b}{use_a}")
        };
        write(
            directory.path(),
            "workspace/entry.yaml",
            &format!("openapi: 3.2.0\ncomponents:\n  schemas:\n{uses}"),
        );
        write(
            directory.path(),
            "workspace/a.yaml",
            &format!("openapi: 3.2.0\n{claim}"),
        );
        let b = write(
            directory.path(),
            "workspace/b.yaml",
            "openapi: 3.2.0\ncomponents:\n  schemas:\n    B:\n      $ref: '#/components/schemas/C'\n    C:\n      type: string\n",
        );
        symlink(&b, directory.path().join("workspace/alias.yaml"))
            .expect("fixture symlink should be created");
        let config = resolved_config(directory.path(), "");
        let diagnostic = assert_load_code(&config, CODE_DUPLICATE_RESOURCE);
        // The temporary directory differs per call; what the claim names inside it does not.
        let message = diagnostic.message.replace(
            &format!("file://{}", directory.path().display()),
            "file://<tmp>",
        );
        Diagnostic {
            message,
            ..diagnostic
        }
    }

    /// A claim on the location of another local document is refused whichever of the two is reached first and however either names that file, so no document's own references can resolve into the claimant: every pair of orders below reports the one diagnostic, at the claim.
    #[test]
    fn a_claim_on_another_documents_location_is_refused_in_either_order() {
        const SELF_CLAIM: &str = "$self: b.yaml\ncomponents:\n  schemas:\n    A:\n      type: integer\n    C:\n      type: boolean\n";
        const SELF_ALIAS_CLAIM: &str =
            "$self: alias.yaml\ncomponents:\n  schemas:\n    A:\n      type: integer\n";
        const ID_CLAIM: &str =
            "components:\n  schemas:\n    A:\n      $id: b.yaml\n      type: integer\n";
        const ID_ALIAS_CLAIM: &str =
            "components:\n  schemas:\n    A:\n      $id: alias.yaml\n      type: integer\n";
        let self_refusal = |claimed: &str| {
            (
                Some("workspace/a.yaml".to_owned()),
                Some("/$self".to_owned()),
                format!(
                    "$self 'file://<tmp>/workspace/{claimed}' names the location of another document; one URI names one resource"
                ),
            )
        };
        let id_refusal = |claimed: &str| {
            (
                Some("workspace/a.yaml".to_owned()),
                Some("/components/schemas/A/$id".to_owned()),
                format!(
                    "$id 'file://<tmp>/workspace/{claimed}' names the location of another document; one URI names one resource"
                ),
            )
        };
        for (claim, b_spelling, expected) in [
            (SELF_CLAIM, "b.yaml", self_refusal("b.yaml")),
            (SELF_CLAIM, "b.yaml?v=1", self_refusal("b.yaml")),
            (SELF_CLAIM, "alias.yaml", self_refusal("b.yaml")),
            (SELF_ALIAS_CLAIM, "b.yaml", self_refusal("alias.yaml")),
            (ID_CLAIM, "b.yaml", id_refusal("b.yaml")),
            (ID_CLAIM, "b.yaml?v=1", id_refusal("b.yaml")),
            (ID_CLAIM, "alias.yaml", id_refusal("b.yaml")),
            (ID_ALIAS_CLAIM, "b.yaml", id_refusal("alias.yaml")),
        ] {
            for a_first in [true, false] {
                let diagnostic = claim_conflict(claim, b_spelling, a_first);
                assert_eq!(
                    (
                        diagnostic.source_id.as_deref().map(str::to_owned),
                        diagnostic.json_pointer.as_deref().map(str::to_owned),
                        diagnostic.message
                    ),
                    expected,
                    "{claim} {b_spelling} a_first={a_first}"
                );
            }
        }
    }

    /// A file a claim names decides whether the claim stands, so it is an input of the compile whether or not it exists, and whether the claim stood or was refused.
    #[test]
    fn a_file_a_claim_names_is_an_input() {
        for (claimed, sibling_exists) in [("later.yaml", false), ("sibling.yaml", true)] {
            let directory = TempDir::new().expect("tempdir should be created");
            write(
                directory.path(),
                "workspace/entry.yaml",
                &format!(
                    "openapi: 3.2.0\ncomponents:\n  schemas:\n    Named:\n      $id: {claimed}\n      type: string\n"
                ),
            );
            write(directory.path(), "workspace/sibling.yaml", "{}\n");
            let config = resolved_config(directory.path(), "");
            let mut inputs = InputRecorder::on();
            let mut sink = DiagnosticSink::new();

            let loaded = load_graph(&config, &mut inputs, &mut sink);

            assert_eq!(loaded.is_none(), sibling_exists, "{claimed}");
            let named = fs::canonicalize(directory.path().join("workspace"))
                .expect("workspace exists")
                .join(claimed);
            assert!(
                inputs.into_inputs().iter().any(
                    |input| input.path == named && input.kind == crate::inputs::InputKind::File
                ),
                "{claimed}"
            );
        }
    }

    /// A claim naming no local file is a URI like any other, so a query or a trailing slash makes a different resource even though both spell the same path.
    #[test]
    fn claims_naming_no_file_are_distinct_by_uri() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.2.0\ncomponents:\n  schemas:\n    V1:\n      $id: thing.json?version=1\n      type: string\n    V2:\n      $id: thing.json?version=2\n      type: integer\n    Base:\n      $id: schemas/\n      type: boolean\n    Bare:\n      $id: schemas\n      type: number\n    UseV2:\n      $ref: thing.json?version=2\n",
        );
        let config = resolved_config(directory.path(), "");

        let graph = load_ok(&config);

        assert_eq!(
            edge_targets(&graph),
            [(
                "thing.json?version=2".to_owned(),
                0,
                "/components/schemas/V2".to_owned()
            )]
        );
    }

    /// A `$self` may name its own file under another spelling, a symlink to it included, and a path that is no readable document: a directory, or a file outside every authorized root.
    #[test]
    fn a_self_naming_no_other_readable_document_is_kept() {
        for self_uri in [
            "./entry.yaml",
            "self-alias.yaml",
            "nested",
            "../outside.yaml",
        ] {
            let directory = TempDir::new().expect("tempdir should be created");
            write(
                directory.path(),
                "workspace/entry.yaml",
                &format!(
                    "openapi: 3.2.0\n$self: {self_uri}\ncomponents:\n  schemas:\n    Local:\n      $ref: '#/components/schemas/Target'\n    Target:\n      type: string\n"
                ),
            );
            write(directory.path(), "workspace/nested/inner.yaml", "{}\n");
            write(directory.path(), "outside.yaml", "{}\n");
            std::os::unix::fs::symlink(
                directory.path().join("workspace/entry.yaml"),
                directory.path().join("workspace/self-alias.yaml"),
            )
            .expect("fixture symlink should be created");
            let config = resolved_config(directory.path(), "");

            let graph = load_ok(&config);

            assert_eq!(
                edge_targets(&graph),
                [(
                    "#/components/schemas/Target".to_owned(),
                    0,
                    "/components/schemas/Target".to_owned()
                )],
                "{self_uri}"
            );
        }
    }

    /// A retrieved document may not claim a local file already read, however its own bytes are pinned.
    #[test]
    fn a_retrieved_document_may_not_claim_the_local_entry() {
        const SHARED_URI: &str = "https://specs.example.test/shared.yaml";
        // The entry, already read, and a local file the entry references only afterwards.
        for claimed in ["entry.yaml", "local.yaml"] {
            let directory = TempDir::new().expect("tempdir should be created");
            write(
                directory.path(),
                "workspace/entry.yaml",
                &format!(
                    "openapi: 3.2.0\ncomponents:\n  schemas:\n    Shared:\n      $ref: {SHARED_URI}#/Shared\n    Local:\n      $ref: local.yaml#/Local\n"
                ),
            );
            write(
                directory.path(),
                "workspace/local.yaml",
                "Local:\n  type: string\n",
            );
            let workspace = Url::from_directory_path(
                fs::canonicalize(directory.path().join("workspace")).expect("workspace exists"),
            )
            .expect("absolute directory");
            let claimed_uri = workspace.join(claimed).expect("joins");
            let shared =
                format!("openapi: 3.2.0\n$self: {claimed_uri}\nShared:\n  type: boolean\n");
            let config = resolved_config(
                directory.path(),
                &remote_block(&["specs.example.test"], "", &[(SHARED_URI, &shared)]),
            );
            let fetcher = RecordingFetcher::new([(SHARED_URI, body(&shared))]);

            let diagnostic = assert_retrieval_code(&config, &fetcher, CODE_LOCAL_FROM_RETRIEVED);

            assert_eq!(
                diagnostic.source_id.as_deref(),
                Some(SHARED_URI),
                "{claimed}"
            );
            assert_eq!(
                diagnostic.json_pointer.as_deref(),
                Some("/$self"),
                "{claimed}"
            );
        }
    }

    /// An Example Object reached through a `$ref` from an `examples` entry is still one, whether the reference names a whole file or a pointer into one, so a `$ref` inside its `dataValue` or `value` is data.
    #[test]
    fn a_referenced_example_objects_data_is_never_walked() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.2.0\npaths:\n  /r:\n    get:\n      responses:\n        '200':\n          description: ok\n          content:\n            application/json:\n              examples:\n                whole:\n                  $ref: example.yaml\n                pointed:\n                  $ref: examples.yaml#/Ex\n",
        );
        write(
            directory.path(),
            "workspace/example.yaml",
            "summary: A JSON Reference payload\ndataValue:\n  $ref: missing.yaml\n",
        );
        write(
            directory.path(),
            "workspace/examples.yaml",
            "Ex:\n  dataValue:\n    $ref: missing.yaml\n  value:\n    $ref: missing.yaml\n",
        );
        let config = resolved_config(directory.path(), "");

        let graph = load_ok(&config);

        assert_eq!(
            edge_targets(&graph),
            [
                ("example.yaml".to_owned(), 1, String::new()),
                ("examples.yaml#/Ex".to_owned(), 2, "/Ex".to_owned()),
            ]
        );
    }

    /// A header named `serializedValue` is walked even below a component named `examples`, which the walk cannot tell from an `examples` map.
    #[test]
    fn a_header_named_serialized_value_is_walked_below_a_component_named_examples() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.2.0\ncomponents:\n  responses:\n    examples:\n      description: ok\n      headers:\n        serializedValue:\n          $ref: headers.yaml#/H\n",
        );
        write(
            directory.path(),
            "workspace/headers.yaml",
            "H:\n  schema:\n    type: integer\n",
        );
        let config = resolved_config(directory.path(), "");

        let graph = load_ok(&config);

        assert_eq!(
            edge_targets(&graph),
            [("headers.yaml#/H".to_owned(), 1, "/H".to_owned())]
        );
    }

    /// `dataValue` is data only inside an Example Object; a header of that name is a header like any other.
    #[test]
    fn only_an_example_objects_data_value_is_skipped() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.1.0\npaths:\n  /r:\n    get:\n      responses:\n        '200':\n          description: ok\n          headers:\n            dataValue:\n              $ref: header.yaml#/Header\n",
        );
        write(
            directory.path(),
            "workspace/header.yaml",
            "Header:\n  schema:\n    type: string\n",
        );
        let config = resolved_config(directory.path(), "");

        let graph = load_ok(&config);

        assert_eq!(
            edge_targets(&graph),
            [("header.yaml#/Header".to_owned(), 1, "/Header".to_owned())]
        );
    }

    /// A `$dynamicRef` reaching a `$self` document by where it was read from finds the dynamic anchor that document keys by its `$self`.
    #[test]
    fn a_dynamic_ref_by_retrieval_uri_finds_the_anchor_under_self() {
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            "openapi: 3.2.0\ncomponents:\n  schemas:\n    Load:\n      $ref: other.yaml#/components/schemas/Tree\n    ByLocation:\n      $dynamicRef: other.yaml#node\n",
        );
        write(
            directory.path(),
            "workspace/other.yaml",
            "openapi: 3.2.0\n$self: v1/other\ncomponents:\n  schemas:\n    Tree:\n      $dynamicAnchor: node\n      type: object\n",
        );
        std::os::unix::fs::symlink(
            directory.path().join("workspace/other.yaml"),
            directory.path().join("workspace/alias.yaml"),
        )
        .expect("fixture symlink should be created");
        let config = resolved_config(directory.path(), "");
        let graph = load_ok(&config);

        // A symlink spells the same file, so it reaches the same document.
        for reference in ["other.yaml#node", "alias.yaml#node"] {
            assert_eq!(
                graph
                    .resolve_dynamic_ref(
                        graph.entry().id,
                        "/components/schemas/ByLocation",
                        reference
                    )
                    .expect("the anchor is known"),
                DynamicResolution::Pinned(NodeLocation {
                    doc_id: DocId(1),
                    json_pointer: "/components/schemas/Tree".to_owned(),
                }),
                "{reference}"
            );
        }
        // A URI naming no document in the graph is left as written, and no anchor arms it.
        assert_eq!(
            graph
                .resolve_dynamic_ref(
                    graph.entry().id,
                    "/components/schemas/ByLocation",
                    "https://elsewhere.example.test/other#node"
                )
                .expect("the URI is well-formed"),
            DynamicResolution::Plain
        );
    }

    /// The same holds for a retrieved document reached by the URI it was retrieved from.
    #[test]
    fn a_dynamic_ref_by_a_retrieved_documents_uri_finds_the_anchor_under_self() {
        const OTHER_URI: &str = "https://specs.example.test/other.yaml";
        const OTHER: &str = "openapi: 3.2.0\n$self: v1/other\ncomponents:\n  schemas:\n    Tree:\n      $dynamicAnchor: node\n      type: object\n";
        let directory = TempDir::new().expect("tempdir should be created");
        write(
            directory.path(),
            "workspace/entry.yaml",
            &format!(
                "openapi: 3.2.0\ncomponents:\n  schemas:\n    Load:\n      $ref: {OTHER_URI}#/components/schemas/Tree\n"
            ),
        );
        let config = resolved_config(
            directory.path(),
            &remote_block(&["specs.example.test"], "", &[(OTHER_URI, OTHER)]),
        );
        let fetcher = RecordingFetcher::new([(OTHER_URI, body(OTHER))]);
        let (graph, diagnostics) = load_retrieving(&config, &fetcher);
        assert_eq!(diagnostics, []);
        let graph = graph.expect("graph should load");

        assert_eq!(
            graph
                .resolve_dynamic_ref(
                    graph.entry().id,
                    "/components/schemas/Load",
                    &format!("{OTHER_URI}#node")
                )
                .expect("the anchor is known"),
            DynamicResolution::Pinned(NodeLocation {
                doc_id: DocId(1),
                json_pointer: "/components/schemas/Tree".to_owned(),
            })
        );
    }
}
