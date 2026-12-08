//! Once every document of a graph is loaded, the conversion problems of a Swagger 2.0 document the entry reads only in part are kept where the graph reads it.

use std::collections::{BTreeMap, BTreeSet};

use crate::diag::{Diagnostic, keep_first_of_each};
use crate::loader::{DocId, Document, DocumentOrigin, ReferenceEdge};

/// A Swagger 2.0 document as it was admitted: what converting it reported.
#[derive(Debug)]
pub(crate) struct Admitted {
    pub(crate) document: DocId,
    pub(crate) diagnostics: Vec<Diagnostic>,
    pub(crate) anchors: Vec<Vec<String>>,
}

/// Returns every conversion diagnostic of the graph in document order, a referenced document reporting only what lies where the graph reads it.
///
/// `visited` is every node the walk reached, as 3.0 pointers.
pub(crate) fn run<'walk>(
    documents: &[Document],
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
    let reached = if admitted.iter().any(|admitted| admitted.document != entry) {
        reached_nodes(documents, visited, edges, entry)
    } else {
        BTreeMap::new()
    };
    let mut kept = Vec::new();
    let empty = BTreeSet::new();
    for admitted in admitted {
        let images = reached.get(&admitted.document).unwrap_or(&empty);
        for (diagnostic, anchors) in admitted.diagnostics.into_iter().zip(admitted.anchors) {
            if admitted.document != entry && !anchors.iter().any(|anchor| reaches(images, anchor)) {
                continue;
            }
            kept.push(diagnostic);
        }
    }
    keep_first_of_each(&mut kept, 0);
    kept
}

/// The 2.0 pointers of every node the walk reached in each Swagger 2.0 document other than the entry.
fn reached_nodes<'walk>(
    documents: &[Document],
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
            && let DocumentOrigin::Swagger2(origin) = &documents[document.0].origin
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

#[cfg(test)]
mod tests;
