//! A Swagger 2.0 document can read schemas from a document of schemas, one that declares neither `swagger` nor `openapi`, and such schemas are written in the Swagger 2.0 dialect, so they are rewritten where they stand by the rules a Swagger 2.0 document's own schemas are converted by.
//!
//! A schema an OpenAPI document reads too would change under that document if it were rewritten, so one holding a keyword the dialect rewrites is reported and keeps its keywords as written.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde_json::{Map, Value};

use super::schema::{FileFormat, SchemaMember, schema_member, single_type};
use super::{CODE_SWAGGER_SHARED_FRAGMENT, Converter, Dialect};
use crate::diag::{Diagnostic, Severity};
use crate::loader::{
    DocId, Document, DocumentOrigin, FragmentOrigin, PositionKind, ReferenceEdge, WalkContext,
    array_child_context, child_context, evaluate_pointer, push_pointer_index, push_pointer_token,
    reads_item_schema,
};

/// A node of a document, by its escaped pointer.
type Node = (DocId, String);

/// The kind of document whose references reach a document of schemas.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Reader {
    Swagger2,
    OpenApi,
}

/// The kind of reader `document` is, or `None` for a document of schemas.
fn reader(document: &Document) -> Option<Reader> {
    match &document.origin {
        DocumentOrigin::Swagger2(_) => Some(Reader::Swagger2),
        DocumentOrigin::OpenApi | DocumentOrigin::Swagger2Fragment(_) => {
            document.oas_version.map(|_| Reader::OpenApi)
        }
    }
}

/// Whether `document` is a document of schemas other than the entry, which is read in the dialect of the documents that reach it.
fn is_fragment(document: &Document, entry: DocId) -> bool {
    document.id != entry
        && document.oas_version.is_none()
        && matches!(document.origin, DocumentOrigin::OpenApi)
}

/// Every schema the references of one kind of reader reach in documents of schemas, walked by the loader's own rules.
struct Region<'doc> {
    documents: &'doc [Document],
    /// The references out of each node of a document of schemas.
    hops: &'doc BTreeMap<(DocId, &'doc str), Vec<&'doc ReferenceEdge>>,
    entry: DocId,
    item_schema: bool,
    visited: BTreeSet<(DocId, String, WalkContext)>,
    /// Each schema reached, with the first reader document, in source-id order, that reaches it.
    schemas: BTreeMap<Node, DocId>,
    /// The schemas reached as a member of a schema, which a walk from that schema rewrites.
    members: BTreeSet<Node>,
}

impl<'doc> Region<'doc> {
    /// Walks the node `value` at `pointer` in `document` as the loader does, `member` saying whether it is a member of a schema.
    fn visit(
        &mut self,
        origin: DocId,
        document: DocId,
        value: &'doc Value,
        pointer: &mut String,
        context: WalkContext,
        member: bool,
    ) {
        let Value::Object(object) = value else {
            if let Value::Array(elements) = value {
                self.visit_elements(origin, document, elements, pointer, context, member);
            }
            return;
        };
        if context == WalkContext::Schema {
            let node = (document, pointer.clone());
            if member {
                self.members.insert(node.clone());
            }
            self.schemas.entry(node).or_insert(origin);
        }
        if !self.visited.insert((document, pointer.clone(), context)) {
            return;
        }
        let references = context.reads_references();
        if references && object.contains_key("$ref") {
            let hops = self.hops.get(&(document, pointer.as_str())).into_iter();
            for edge in hops.flatten() {
                let target = &self.documents[edge.to.doc_id.0];
                if is_fragment(target, self.entry)
                    && let Ok(value) = evaluate_pointer(&target.value, &edge.to.json_pointer)
                {
                    let mut pointer = edge.to.json_pointer.clone();
                    self.visit(origin, target.id, value, &mut pointer, context, false);
                }
            }
        }
        let inside = context == WalkContext::Schema
            || (member && matches!(context, WalkContext::SchemaMap | WalkContext::SchemaArray));
        for (name, child) in object {
            if references && matches!(name.as_str(), "$ref" | "$id") {
                continue;
            }
            let child_context = child_context(context, pointer, name, child, self.item_schema);
            if child_context == WalkContext::Skip {
                continue;
            }
            let length = pointer.len();
            push_pointer_token(pointer, name);
            self.visit(origin, document, child, pointer, child_context, inside);
            pointer.truncate(length);
        }
    }

    fn visit_elements(
        &mut self,
        origin: DocId,
        document: DocId,
        elements: &'doc [Value],
        pointer: &mut String,
        context: WalkContext,
        member: bool,
    ) {
        // An array is reached through the object holding it, which is walked once, or as the target of a reference.
        let child_context = array_child_context(context);
        let inside = member && context == WalkContext::SchemaArray;
        let elements = elements
            .iter()
            .enumerate()
            .filter(|_| child_context != WalkContext::Skip);
        for (index, element) in elements {
            let length = pointer.len();
            push_pointer_index(pointer, index);
            self.visit(origin, document, element, pointer, child_context, inside);
            pointer.truncate(length);
        }
    }
}

/// Rewrites, where they stand, the schemas Swagger 2.0 documents read in documents of schemas, returning what the rewrite reports, in source-id order.
///
/// A rewritten document records, for each key it renamed or synthesized, the key it came from.
pub(super) fn rewrite(
    documents: &mut [Document],
    edges: &[ReferenceEdge],
    entry: DocId,
) -> Vec<Diagnostic> {
    let swagger2_reads_fragment = edges.iter().any(|edge| {
        reader(&documents[edge.from.doc_id.0]) == Some(Reader::Swagger2)
            && is_fragment(&documents[edge.to.doc_id.0], entry)
    });
    if !swagger2_reads_fragment {
        return Vec::new();
    }
    let Regions { roots, shared } = regions(documents, edges, entry);
    let mut fragments = roots.keys().copied().collect::<Vec<_>>();
    fragments.sort_by(|first, second| {
        documents[first.0]
            .source_id
            .cmp(&documents[second.0].source_id)
    });
    let empty = Map::new();
    let unshared = BTreeMap::new();
    let mut diagnostics = Vec::new();
    for fragment in fragments {
        let source_id = documents[fragment.0].source_id.clone();
        let shared = shared.get(&fragment).unwrap_or(&unshared);
        let mut converter = Converter::fragment(&empty, &source_id, shared);
        for pointer in &roots[&fragment] {
            // A root under a key an earlier root's rewrite removed, such as a schema written as the value of `x-nullable`, is gone.
            if let Some(slot) = documents[fragment.0].value.pointer_mut(pointer) {
                let schema = std::mem::take(slot);
                *slot = converter.schema(&schema, pointer, pointer, FileFormat::Binary);
            }
        }
        if !converter.reverse.is_empty() {
            documents[fragment.0].origin = DocumentOrigin::Swagger2Fragment(FragmentOrigin {
                reverse: Arc::new(converter.reverse),
            });
        }
        diagnostics.extend(converter.diagnostics);
    }
    diagnostics
}

/// The source ids and pointers a reference joins, which order the references a walk starts from.
fn order<'doc>(
    documents: &'doc [Document],
    edge: &'doc ReferenceEdge,
) -> (&'doc str, &'doc str, &'doc str, &'doc str) {
    (
        documents[edge.from.doc_id.0].source_id.as_str(),
        edge.from.json_pointer.as_str(),
        documents[edge.to.doc_id.0].source_id.as_str(),
        edge.to.json_pointer.as_str(),
    )
}

/// Where the documents of schemas a Swagger 2.0 document reads are rewritten.
struct Regions {
    /// For each such document, the schemas a rewrite starts from: every schema a Swagger 2.0 document reaches that is no member of another it reaches.
    roots: BTreeMap<DocId, BTreeSet<String>>,
    /// For each such document, the schemas an OpenAPI document reaches too, or inside whose list-valued `items` it reaches one, with the source ids of the first Swagger 2.0 document and the first OpenAPI document reaching each.
    shared: BTreeMap<DocId, BTreeMap<String, (String, String)>>,
}

/// Walks, from every reference out of a Swagger 2.0 document and out of an OpenAPI document into a document of schemas, what each kind of reader reaches there, following references between documents of schemas.
fn regions(documents: &[Document], edges: &[ReferenceEdge], entry: DocId) -> Regions {
    let mut hops = BTreeMap::<(DocId, &str), Vec<&ReferenceEdge>>::new();
    let mut starts = Vec::new();
    for edge in edges {
        let from = &documents[edge.from.doc_id.0];
        if is_fragment(from, entry) {
            hops.entry((from.id, edge.from.json_pointer.as_str()))
                .or_default()
                .push(edge);
        } else if let Some(reader) = reader(from)
            && is_fragment(&documents[edge.to.doc_id.0], entry)
        {
            starts.push((reader, edge));
        }
    }
    // Taken in source-id order, so the first reader recorded for a schema is the same whatever order the walk reached them in.
    starts
        .sort_by(|(_, first), (_, second)| order(documents, first).cmp(&order(documents, second)));
    let item_schema = reads_item_schema(documents[entry.0].oas_version);
    let walk = |kind: Reader| {
        let mut region = Region {
            documents,
            hops: &hops,
            entry,
            item_schema,
            visited: BTreeSet::new(),
            schemas: BTreeMap::new(),
            members: BTreeSet::new(),
        };
        // The loader evaluated every target already.
        let targets = starts
            .iter()
            .filter(|(reader, _)| *reader == kind)
            .filter_map(|(_, edge)| {
                let target = &documents[edge.to.doc_id.0];
                Some((
                    edge,
                    target.id,
                    evaluate_pointer(&target.value, &edge.to.json_pointer).ok()?,
                ))
            });
        for (edge, target, value) in targets {
            // A Swagger 2.0 document reads a parameter or a response there, as the loader does.
            let context = match (edge.position, kind) {
                (PositionKind::Schema, _) => WalkContext::Schema,
                (PositionKind::NonSchema, Reader::Swagger2) => WalkContext::Swagger2Object,
                (PositionKind::NonSchema, Reader::OpenApi) => WalkContext::NonSchema,
            };
            let mut pointer = edge.to.json_pointer.clone();
            region.visit(
                edge.from.doc_id,
                target,
                value,
                &mut pointer,
                context,
                false,
            );
        }
        (region.schemas, region.members)
    };
    let (swagger2, members) = walk(Reader::Swagger2);
    let (openapi, _) = walk(Reader::OpenApi);
    let mut regions = Regions {
        roots: BTreeMap::new(),
        shared: BTreeMap::new(),
    };
    for (node, origin) in &swagger2 {
        let (document, pointer) = node;
        if let Some(other) = openapi
            .get(node)
            .or_else(|| tuple_reader(documents, &openapi, node))
        {
            regions.shared.entry(*document).or_default().insert(
                pointer.clone(),
                (
                    documents[origin.0].source_id.clone(),
                    documents[other.0].source_id.clone(),
                ),
            );
        }
        if !members.contains(node) {
            regions
                .roots
                .entry(*document)
                .or_default()
                .insert(pointer.clone());
        }
    }
    regions
}

/// The first OpenAPI document, in source-id order, that reads a schema inside the list-valued `items` of the schema at `node`, which rewriting that schema would remove.
fn tuple_reader<'map>(
    documents: &[Document],
    openapi: &'map BTreeMap<Node, DocId>,
    (document, pointer): &Node,
) -> Option<&'map DocId> {
    let schema = documents[document.0].value.pointer(pointer)?;
    schema.get("items")?.as_array()?;
    let inside = format!("{pointer}/items/");
    openapi
        .range((*document, inside.clone())..)
        .take_while(|((other, nested), _)| other == document && nested.starts_with(&inside))
        .map(|(_, origin)| origin)
        .min_by_key(|origin| documents[origin.0].source_id.as_str())
}

impl<'doc> Converter<'doc> {
    /// Whether this converter rewrites the schemas of a document of schemas where they stand.
    pub(super) const fn is_fragment(&self) -> bool {
        matches!(self.dialect, Dialect::Fragment { .. })
    }

    /// The Swagger 2.0 and OpenAPI documents that both read the schema `object` at `from`, when it holds a keyword the dialect rewrites.
    pub(super) fn shared_rewrite(
        &self,
        from: &str,
        object: &Map<String, Value>,
    ) -> Option<(&'doc str, &'doc str)> {
        let Dialect::Fragment { shared } = self.dialect else {
            return None;
        };
        let (swagger, openapi) = shared.get(from)?;
        rewrites(object).then_some((swagger, openapi))
    }

    /// Reports a schema both kinds of document read that holds a keyword the dialect rewrites, keeping its own keywords as written and walking the schemas it holds.
    pub(super) fn shared_schema(
        &mut self,
        object: &Map<String, Value>,
        (swagger, openapi): (&str, &str),
        from: &mut String,
        to: &mut String,
        file: FileFormat,
    ) -> Value {
        self.push_swagger_diagnostic(
            CODE_SWAGGER_SHARED_FRAGMENT,
            Severity::Error,
            format!(
                "schema is reached from the Swagger 2.0 document '{swagger}' and the OpenAPI document '{openapi}', so its Swagger 2.0 keywords would change what the OpenAPI document reads; split it into two documents"
            ),
            from,
        );
        let mut converted = Map::with_capacity(object.len());
        for (key, value) in object {
            let member = match schema_member(key, value) {
                // The loader reads each element of a list-valued `items` as a schema, as the OpenAPI document does.
                SchemaMember::Tuple => {
                    self.descend(key, value, SchemaMember::SchemaArray, from, to, file)
                }
                _ => self.walk_member(key, value, from, to, file),
            };
            converted.insert(key.clone(), member);
        }
        Value::Object(converted)
    }
}

/// Whether the dialect rewrites a keyword of the schema `object`: `x-nullable`, `type: file`, a `type` list, a string `discriminator`, a list-valued `items`, or an array without `items`.
fn rewrites(object: &Map<String, Value>) -> bool {
    object.contains_key("x-nullable")
        || object.get("discriminator").is_some_and(Value::is_string)
        || object.get("items").is_some_and(Value::is_array)
        || match object.get("type") {
            Some(Value::Array(_)) => true,
            Some(declared) => match single_type(declared) {
                Some("file") => true,
                Some("array") => !object.contains_key("items"),
                _ => false,
            },
            None => false,
        }
}
