//! Once every document of a graph is loaded, each Swagger 2.0 document that reads parameters, responses or schemas from another document is converted again with those targets in hand, and the conversion problems of a document the entry reads only in part are kept where the graph reads it.
//!
//! A `parameters` list element, an operation's response, or a root parameter or response whose `$ref` names another document is replaced by a copy of the object its chain of references ends at, and the document is converted from that tree.
//! A schema in the copy that would move to a new base is written as a reference to where it stands, so the converted copy reads the same nodes the original does.

use std::borrow::{Borrow, Cow};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde_json::{Map, Value};
use url::Url;

use super::parameters::{is_method, reference_object};
use super::pointer_map::Mode;
use super::references::{Position, local_node, names_this_document, node_in, rebase_references};
use super::{CODE_SWAGGER_BODY_AND_FORM, CODE_SWAGGER_SECOND_BODY, Conversion, convert};
use crate::diag::{Diagnostic, keep_first_of_each};
use crate::loader::{
    DocId, Document, DocumentOrigin, ReferenceEdge, Swagger2Origin, append_pointer,
    evaluate_pointer, percent_decode,
};

/// A Swagger 2.0 document as it was admitted: its 2.0 tree and what converting it reported.
#[derive(Debug)]
pub(crate) struct Admitted {
    pub(crate) document: DocId,
    /// The tree as written, before conversion.
    pub(crate) root: Value,
    pub(crate) diagnostics: Vec<Diagnostic>,
    pub(crate) anchors: Vec<Vec<String>>,
    /// Whether the conversion kept a `$ref` to another document, so converting the document again with the graph in hand can change it.
    pub(crate) external: bool,
}

/// A document and the escaped, percent-decoded pointer of a node in it.
type Location = (DocId, String);

/// The tree a node of a reference chain stands in.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Tree {
    /// The tree being converted.
    Own,
    /// A Swagger 2.0 document as written, whose references are in 2.0 vocabulary.
    Swagger2(DocId),
    /// Any other document, as loaded.
    Loaded(DocId),
}

/// One node of a reference chain.
#[derive(Debug)]
pub(crate) struct Place<'doc> {
    tree: Tree,
    /// The escaped, percent-decoded pointer of the node in its tree.
    pointer: String,
    pub(crate) node: &'doc Value,
}

/// Where a chain of `$ref`s starting in the tree being converted ends.
#[derive(Debug)]
pub(crate) struct Chain<'doc> {
    pub(crate) end: Place<'doc>,
    /// The document of the last hop, or `None` when no hop left the tree being converted.
    document: Option<DocId>,
    /// The document of the first hop.
    first: Option<DocId>,
    hops: usize,
}

/// Where the `$ref`s of a Swagger 2.0 document being converted again lead.
#[derive(Clone, Copy, Debug)]
pub(crate) struct External<'doc> {
    resolver: &'doc Resolver<'doc>,
    /// The document being converted.
    document: DocId,
}

/// The targets of every reference the loader followed, read from the walk's edges.
#[derive(Debug)]
pub(crate) struct Resolver<'doc> {
    documents: BTreeMap<DocId, &'doc Document>,
    /// The 2.0 trees, as written, of the Swagger 2.0 documents.
    roots: BTreeMap<DocId, &'doc Map<String, Value>>,
    /// The target of a `$ref` from a Swagger 2.0 document, by the reference as written: a converted schema carries no `$id`, so every reference in one document shares one base.
    by_reference: BTreeMap<(DocId, Cow<'doc, str>), Location>,
    /// The `$ref` from any other document, by the pointer it stands at, since a schema there may move the base with `$id`.
    by_location: BTreeMap<(DocId, &'doc str), &'doc ReferenceEdge>,
}

impl<'doc> Resolver<'doc> {
    fn new(
        documents: &'doc [Document],
        admitted: &'doc [Admitted],
        edges: &'doc [ReferenceEdge],
    ) -> Self {
        let roots = admitted
            .iter()
            .filter_map(|admitted| Some((admitted.document, admitted.root.as_object()?)))
            .collect::<BTreeMap<_, _>>();
        let mut by_reference = BTreeMap::new();
        let mut by_location = BTreeMap::new();
        for edge in edges {
            if !roots.contains_key(&edge.from.doc_id) {
                by_location
                    .entry((edge.from.doc_id, edge.from.json_pointer.as_str()))
                    .or_insert(edge);
            } else if !names_this_document(&edge.reference)
                && let Some(target) = edge_target(&roots, edge)
            {
                by_reference
                    .entry((edge.from.doc_id, Cow::Borrowed(edge.reference.as_str())))
                    .or_insert(target);
            }
        }
        Self {
            documents: documents
                .iter()
                .map(|document| (document.id, document))
                .collect(),
            roots,
            by_reference,
            by_location,
        }
    }

    /// The node at `pointer` in `document`, read in its 2.0 tree when it is a Swagger 2.0 document.
    fn place(&self, document: DocId, pointer: String) -> Option<(Option<DocId>, Place<'doc>)> {
        let (tree, node) = match self.roots.get(&document) {
            Some(root) => (Tree::Swagger2(document), node_in(root, &pointer)?),
            None => (
                Tree::Loaded(document),
                evaluate_pointer(&self.documents.get(&document)?.value, &pointer).ok()?,
            ),
        };
        Some((
            Some(document),
            Place {
                tree,
                pointer,
                node,
            },
        ))
    }

    /// One hop of a chain from the node `from` along its `$ref`.
    fn hop(
        &self,
        referring: DocId,
        from: &Place<'doc>,
        reference: &str,
    ) -> Option<(Option<DocId>, Place<'doc>)> {
        match from.tree {
            // A same-document hop inside the tree being converted is taken by `follow` itself.
            Tree::Swagger2(document) if names_this_document(reference) => {
                let (pointer, node) = local_node(self.roots.get(&document)?, reference)?;
                Some((
                    Some(document),
                    Place {
                        tree: Tree::Swagger2(document),
                        pointer,
                        node,
                    },
                ))
            }
            Tree::Own | Tree::Swagger2(_) => {
                let document = match from.tree {
                    Tree::Swagger2(document) => document,
                    Tree::Own | Tree::Loaded(_) => referring,
                };
                let (target, pointer) = self
                    .by_reference
                    .get(&(document, Cow::Borrowed(reference)))?;
                self.place(*target, pointer.clone())
            }
            Tree::Loaded(document) => {
                let edge = self.by_location.get(&(document, from.pointer.as_str()))?;
                let (target, pointer) = edge_target(&self.roots, edge)?;
                self.place(target, pointer)
            }
        }
    }
}

/// The document an edge reaches and the pointer of its target there: the fragment as written for a Swagger 2.0 document, read in its 2.0 tree, and the node the loader reached for any other.
fn edge_target(
    roots: &BTreeMap<DocId, &Map<String, Value>>,
    edge: &ReferenceEdge,
) -> Option<Location> {
    let pointer = if roots.contains_key(&edge.to.doc_id) {
        fragment_pointer(&edge.reference)?
    } else {
        edge.to.json_pointer.clone()
    };
    Some((edge.to.doc_id, pointer))
}

/// The percent-decoded JSON Pointer a reference's fragment writes, the empty pointer when it has none, or `None` for a plain-name fragment.
fn fragment_pointer(reference: &str) -> Option<String> {
    let fragment = reference
        .split_once('#')
        .map_or("", |(_, fragment)| fragment);
    let pointer = percent_decode(fragment).ok()?;
    (pointer.is_empty() || pointer.starts_with('/')).then_some(pointer)
}

/// Follows the `$ref`s from `start`, a node of the tree `own` being converted, to the node that holds none: same-document references inside the tree each hop stands in, and references to other documents through the graph when it is loaded.
///
/// `None` when a hop names nothing, a reference cycle, or a reference to another document before the graph is loaded.
pub(crate) fn follow<'doc>(
    own: &'doc Map<String, Value>,
    external: Option<External<'doc>>,
    start: &'doc Value,
) -> Option<Chain<'doc>> {
    let mut chain = Chain {
        end: Place {
            tree: Tree::Own,
            pointer: String::new(),
            node: start,
        },
        document: None,
        first: None,
        hops: 0,
    };
    let mut seen = BTreeSet::new();
    while let Some(Value::String(reference)) = chain.end.node.get("$ref") {
        let (document, place) = match (chain.end.tree, external) {
            (Tree::Own, _) if names_this_document(reference) => {
                let (pointer, node) = local_node(own, reference)?;
                (
                    None,
                    Place {
                        tree: Tree::Own,
                        pointer,
                        node,
                    },
                )
            }
            (_, external) => {
                let external = external?;
                external
                    .resolver
                    .hop(external.document, &chain.end, reference)?
            }
        };
        if !seen.insert((place.tree, place.pointer.clone())) {
            return None;
        }
        if chain.hops == 0 {
            chain.first = document;
        }
        chain.end = place;
        chain.document = document;
        chain.hops += 1;
    }
    Some(chain)
}

/// A node of the tree being converted that the pass replaced by a copy of the object its references end at.
#[derive(Debug)]
struct Copied {
    /// The escaped 2.0 pointer of the replaced node.
    at: String,
    /// The document and pointer of the object copied.
    document: DocId,
    pointer: String,
}

/// A Swagger 2.0 tree with the objects its deferred references name copied in.
struct Resolved {
    tree: Value,
    copies: Vec<Copied>,
    /// The references the copies write to schemas where they stand, each with its target, for the conversion to follow.
    schemas: Vec<(String, Location)>,
}

/// What converting a document again gave.
struct Reconverted {
    conversion: Conversion,
    copies: Vec<Copied>,
}

/// Converts again every Swagger 2.0 document that reads another document, then returns every conversion diagnostic of the graph in document order: those inside a copy move to the document the copy came from, and a referenced document reports only what lies where the graph reads it.
///
/// `visited` is every node the walk reached, as 3.0 pointers.
pub(crate) fn run<'walk>(
    documents: &mut [Document],
    mut admitted: Vec<Admitted>,
    edges: &'walk [ReferenceEdge],
    visited: &mut dyn Iterator<Item = (DocId, &'walk str)>,
    entry: DocId,
) -> Vec<Diagnostic> {
    if admitted.is_empty() {
        return Vec::new();
    }
    // Documents are taken in source-id order, so the order the walk reached them changes nothing.
    admitted.sort_by(|first, second| {
        documents[first.document.0]
            .source_id
            .cmp(&documents[second.document.0].source_id)
    });
    // Read before any document changes, through the maps of the trees the walk read.
    let reached = if admitted.iter().any(|admitted| admitted.document != entry) {
        reached_nodes(documents, visited, edges, entry)
    } else {
        BTreeMap::new()
    };
    let reconverted = if admitted.iter().any(|admitted| admitted.external) {
        reconverted(documents, &admitted, edges)
    } else {
        Vec::new()
    };
    let mut reconverted = reconverted.into_iter().collect::<BTreeMap<_, _>>();
    let mut kept = Vec::new();
    let mut moved = Vec::new();
    let empty = BTreeSet::new();
    for admitted in admitted {
        let document = &mut documents[admitted.document.0];
        let (diagnostics, anchors, copies) = match reconverted.remove(&admitted.document) {
            Some(Reconverted { conversion, copies }) => {
                document.value = conversion.value;
                document.origin = DocumentOrigin::Swagger2(Box::new(Swagger2Origin {
                    reverse: Arc::new(conversion.reverse),
                    forward: conversion.forward,
                }));
                (conversion.diagnostics, conversion.anchors, copies)
            }
            None => (admitted.diagnostics, admitted.anchors, Vec::new()),
        };
        let images = reached.get(&admitted.document).unwrap_or(&empty);
        for (diagnostic, anchors) in diagnostics.into_iter().zip(anchors) {
            if admitted.document != entry && !read_in(images, &anchors) {
                continue;
            }
            match copy_holding(&copies, &diagnostic) {
                Some((copy, tail)) => {
                    let source = documents[copy.document.0].source_id.as_str();
                    let pointer = format!("{}{tail}", copy.pointer);
                    moved.push(diagnostic.with_source(source).with_json_pointer(pointer));
                }
                None => kept.push(diagnostic),
            }
        }
    }
    // Moved after every conversion, so converting the document they moved to cannot drop them.
    kept.extend(moved);
    // The documents of schemas a Swagger 2.0 document reads are rewritten last, from the references the walk followed; converting a Swagger 2.0 document again changes none of them.
    kept.extend(super::fragment::rewrite(documents, edges, entry));
    keep_first_of_each(&mut kept, 0);
    kept
}

/// The conversion diagnostics of a load that stopped, in the order the documents were admitted: a referenced document reports only what lies where the walk had read it before it stopped, as it does once a load succeeds.
///
/// `stop` is the source id and 2.0 pointer of the node the error that stopped the load names, which the walk was reading, so a problem that explains the error, such as why the node is missing, is kept.
pub(crate) fn stopped<'walk, D: Borrow<Document>>(
    documents: &[D],
    admitted: Vec<Admitted>,
    edges: &'walk [ReferenceEdge],
    visited: &mut dyn Iterator<Item = (DocId, &'walk str)>,
    entry: DocId,
    stop: Option<(&str, &str)>,
) -> Vec<Diagnostic> {
    let mut reached = BTreeMap::new();
    if admitted.iter().any(|admitted| admitted.document != entry) {
        reached = reached_nodes(documents, visited, edges, entry);
        if let Some((source, pointer)) = stop
            && let Some(document) = documents
                .iter()
                .map(Borrow::borrow)
                .find(|document| document.id != entry && document.source_id == source)
        {
            reached
                .entry(document.id)
                .or_default()
                .insert(pointer.to_owned());
        }
    }
    let empty = BTreeSet::new();
    let mut kept = Vec::new();
    for admitted in admitted {
        let images = reached.get(&admitted.document).unwrap_or(&empty);
        kept.extend(
            admitted
                .diagnostics
                .into_iter()
                .zip(admitted.anchors)
                .filter(|(_, anchors)| admitted.document == entry || read_in(images, anchors))
                .map(|(diagnostic, _)| diagnostic),
        );
    }
    kept
}

/// Whether any construct a diagnostic was raised under holds, lies inside, or is a node in `images`.
fn read_in(images: &BTreeSet<String>, anchors: &[String]) -> bool {
    anchors.iter().any(|anchor| reaches(images, anchor))
}

/// The 2.0 pointers of every node the walk reached in each Swagger 2.0 document other than the entry.
fn reached_nodes<'walk, D: Borrow<Document>>(
    documents: &[D],
    visited: &mut dyn Iterator<Item = (DocId, &'walk str)>,
    edges: &'walk [ReferenceEdge],
    entry: DocId,
) -> BTreeMap<DocId, BTreeSet<String>> {
    let targets = edges
        .iter()
        .map(|edge| (edge.to.doc_id, edge.to.json_pointer.as_str()));
    let mut reached = BTreeMap::<DocId, BTreeSet<String>>::new();
    for (document, pointer) in visited.chain(targets) {
        if document != entry
            && let DocumentOrigin::Swagger2(origin) = &documents[document.0].borrow().origin
        {
            reached
                .entry(document)
                .or_default()
                .insert(origin.reverse.origin(pointer).into_owned());
        }
    }
    reached
}

/// Whether the construct at `anchor` holds, lies inside, or is a reached node.
fn reaches(images: &BTreeSet<String>, anchor: &str) -> bool {
    let mut prefix = anchor;
    loop {
        if images.contains(prefix) {
            return true;
        }
        let Some(end) = prefix.rfind('/') else {
            break;
        };
        prefix = &prefix[..end];
    }
    let below = format!("{anchor}/");
    images
        .range(below.clone()..)
        .next()
        .is_some_and(|image| image.starts_with(&below))
}

/// The copy a diagnostic of the converted tree lies in and the rest of its pointer, when it reports the copied object rather than the element that refers to it.
///
/// A second body and a body beside form fields are reported at the element, as they are for an element that names a parameter of its own document.
fn copy_holding<'copy, 'diagnostic>(
    copies: &'copy [Copied],
    diagnostic: &'diagnostic Diagnostic,
) -> Option<(&'copy Copied, &'diagnostic str)> {
    let pointer = diagnostic.json_pointer.as_deref()?;
    copies.iter().find_map(|copy| {
        let tail = pointer.strip_prefix(copy.at.as_str())?;
        let at_element = tail.is_empty()
            && matches!(
                diagnostic.code,
                CODE_SWAGGER_BODY_AND_FORM | CODE_SWAGGER_SECOND_BODY
            );
        ((tail.is_empty() || tail.starts_with('/')) && !at_element).then_some((copy, tail))
    })
}

/// Converts again, from their trees with the deferred references resolved, the Swagger 2.0 documents that read another document.
fn reconverted(
    documents: &[Document],
    admitted: &[Admitted],
    edges: &[ReferenceEdge],
) -> Vec<(DocId, Reconverted)> {
    let mut resolver = Resolver::new(documents, admitted, edges);
    let resolved = admitted
        .iter()
        .filter(|admitted| admitted.external)
        .filter_map(|admitted| Some((admitted.document, resolved(&resolver, admitted)?)))
        .collect::<Vec<_>>();
    for (document, resolved) in &resolved {
        for (reference, target) in &resolved.schemas {
            resolver
                .by_reference
                .entry((*document, Cow::Owned(reference.clone())))
                .or_insert_with(|| target.clone());
        }
    }
    let resolver = &resolver;
    resolved
        .into_iter()
        .filter_map(|(document, resolved)| {
            let external = External { resolver, document };
            let source_id = resolver.documents.get(&document)?.source_id.as_str();
            let mut conversion = convert(resolved.tree.as_object()?, source_id, Some(external));
            for copy in &resolved.copies {
                // A response is copied key for key, so no row names it yet: one from the copy's image names the element for every pointer inside it, and the rows the conversion recorded inside the copy name it too.
                if let Some(image) = conversion.forward.image(&copy.at) {
                    let image = image.into_owned();
                    conversion
                        .reverse
                        .insert(image, copy.at.clone(), Mode::Ancestor);
                }
                conversion.reverse.clamp(&copy.at);
            }
            Some((
                document,
                Reconverted {
                    conversion,
                    copies: resolved.copies,
                },
            ))
        })
        .collect()
}

/// A copy of the 2.0 tree of `admitted` with each deferred reference replaced by a copy of what its chain ends at.
fn resolved(resolver: &Resolver<'_>, admitted: &Admitted) -> Option<Resolved> {
    let root = admitted.root.as_object()?;
    let referring = resolver.documents.get(&admitted.document)?;
    let base = referring
        .base_uri()
        .expect("a loaded document's location is representable as a retrieval URI");
    let external = External {
        resolver,
        document: admitted.document,
    };
    let mut tree = admitted.root.clone();
    let mut copies = Vec::new();
    let mut schemas = Vec::new();
    for (at, element, position) in deferred_sites(root) {
        let Some(Value::String(reference)) = element.get("$ref") else {
            continue;
        };
        if names_this_document(reference) {
            continue;
        }
        let Some(replacement) = copy_of(
            resolver, root, external, &base, reference, element, position,
        ) else {
            continue;
        };
        *tree
            .pointer_mut(&at)
            .expect("a deferred site is a node of the tree it was read in") = replacement.value;
        copies.push(Copied {
            at,
            document: replacement.document,
            pointer: replacement.pointer,
        });
        schemas.extend(replacement.schema);
    }
    Some(Resolved {
        tree,
        copies,
        schemas,
    })
}

/// Every node of a 2.0 tree where Swagger 2.0 allows a reference to a parameter or a response: root parameters and responses, each element of a path item's or an operation's `parameters`, and each response of an operation.
fn deferred_sites(root: &Map<String, Value>) -> Vec<(String, &Value, Position)> {
    let mut sites = Vec::new();
    for (section, position) in [
        ("parameters", Position::Parameter),
        ("responses", Position::Response),
    ] {
        if let Some(Value::Object(entries)) = root.get(section) {
            let pointer = append_pointer("", section);
            sites.extend(
                entries
                    .iter()
                    .map(|(name, entry)| (append_pointer(&pointer, name), entry, position)),
            );
        }
    }
    let items = root
        .get("paths")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(template, _)| !template.starts_with("x-"))
        .filter_map(|(template, item)| {
            Some((append_pointer("/paths", template), item.as_object()?))
        });
    for (pointer, item) in items {
        list_sites(&mut sites, item, &pointer);
        let operations = item
            .iter()
            .filter(|(method, _)| is_method(method))
            .filter_map(|(method, operation)| {
                Some((append_pointer(&pointer, method), operation.as_object()?))
            });
        for (pointer, operation) in operations {
            list_sites(&mut sites, operation, &pointer);
            let pointer = append_pointer(&pointer, "responses");
            let responses = operation
                .get("responses")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
                .filter(|(code, _)| !code.starts_with("x-"))
                .map(|(code, entry)| (append_pointer(&pointer, code), entry, Position::Response));
            sites.extend(responses);
        }
    }
    sites
}

/// The elements of the `parameters` list of a path item or an operation at `pointer`.
fn list_sites<'doc>(
    sites: &mut Vec<(String, &'doc Value, Position)>,
    owner: &'doc Map<String, Value>,
    pointer: &str,
) {
    if let Some(Value::Array(elements)) = owner.get("parameters") {
        let pointer = append_pointer(pointer, "parameters");
        sites.extend(elements.iter().enumerate().map(|(index, element)| {
            (
                crate::loader::append_pointer_index(&pointer, index),
                element,
                Position::Parameter,
            )
        }));
    }
}

/// What replaces an element whose `$ref` names another document.
struct Replacement {
    value: Value,
    /// The document and pointer of the object copied.
    document: DocId,
    pointer: String,
    /// The reference the copy writes to its schema, with the schema it names.
    schema: Option<(String, Location)>,
}

/// The copy that replaces `element`, whose `$ref` to another document is `reference`; `None` leaves the element as written.
///
/// A chain the walk never followed, one that ends in an OpenAPI 3.x document, whose object is already 3.x, and one that ends in nothing are left as written.
fn copy_of(
    resolver: &Resolver<'_>,
    root: &Map<String, Value>,
    external: External<'_>,
    base: &Url,
    reference: &str,
    element: &Value,
    position: Position,
) -> Option<Replacement> {
    let chain = follow(root, Some(external), element)?;
    let document = chain.document?;
    let target = resolver.documents.get(&document)?;
    let swagger2 = resolver.roots.contains_key(&document);
    (swagger2 || target.oas_version.is_none()).then_some(())?;
    let target_base = target
        .base_uri()
        .expect("a loaded document's location is representable as a retrieval URI");
    // A reference that names the document the chain ends at, from the referring document.
    let naming = if chain.first == Some(document) {
        reference
            .split_once('#')
            .map_or(reference, |(document, _)| document)
            .to_owned()
    } else {
        relative(base, &target_base)
    };
    let mut copy = chain.end.node.clone();
    // Resolved against the base of the document it was written in, a fragment alone included, and written from the referring one.
    rebase_references(&mut copy, position, &|written| {
        target_base
            .join(written)
            .map_or(written.to_owned(), |url| relative(base, &url))
    });
    let mut schema = None;
    if let Value::Object(object) = &mut copy
        && (position == Position::Response
            || object.get("in").and_then(Value::as_str) == Some("body"))
        && let Some(slot) = object.get_mut("schema")
    {
        // The schema stays where it is, so its own references keep their base.
        let written = if chain.hops == 1 {
            if reference.contains('#') {
                format!("{reference}/schema")
            } else {
                format!("{reference}#/schema")
            }
        } else {
            format!("{naming}#{}/schema", chain.end.pointer.replace('%', "%25"))
        };
        *slot = reference_object(written.clone());
        schema = Some((
            written,
            (document, append_pointer(&chain.end.pointer, "schema")),
        ));
    }
    Some(Replacement {
        value: copy,
        document,
        pointer: chain.end.pointer,
        schema,
    })
}

/// A reference from a document whose base is `base` to `target`, relative wherever the two share an origin.
fn relative(base: &Url, target: &Url) -> String {
    base.make_relative(target)
        .unwrap_or_else(|| target.to_string())
}

#[cfg(test)]
mod tests;
