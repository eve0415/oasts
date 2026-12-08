//! Where the converted OpenAPI 3.0 tree holds each node of a Swagger 2.0 document, so a reference from another document, written in 2.0 vocabulary, resolves to the node it names.

use std::borrow::Cow;
use std::collections::BTreeMap;

/// Maps JSON Pointers into a Swagger 2.0 document to the pointers of the same nodes in its converted OpenAPI 3.0 tree.
///
/// Keys and images are percent-decoded, escaped pointers, matched on whole tokens with the longest prefix winning, and the unmatched tail is appended to the image.
/// A prefix whose image is `None` names a node the conversion dropped, such as a second body parameter, so nothing under it has an image.
/// A pointer no entry covers maps to itself, since the converter copies `paths`, `info` and every other unmoved subtree key for key.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ForwardMap {
    entries: BTreeMap<String, Option<String>>,
}

impl ForwardMap {
    /// Records the image of the 2.0 subtree at `prefix`, replacing any recorded before.
    pub(crate) fn insert(&mut self, prefix: String, image: Option<String>) {
        self.entries.insert(prefix, image);
    }

    /// Records the image of the 2.0 subtree at `prefix` unless one is recorded already, so a node converted at several places names the first.
    pub(crate) fn insert_first(&mut self, prefix: String, image: String) {
        self.entries.entry(prefix).or_insert(Some(image));
    }

    /// Whether `prefix` itself has an entry, an image or none.
    pub(crate) fn contains(&self, prefix: &str) -> bool {
        self.entries.contains_key(prefix)
    }

    /// The 3.0 pointer of the node a 2.0 pointer names, or `None` when the conversion dropped it; allocates only when a tail is appended to a moved prefix.
    pub(crate) fn image<'map>(&'map self, pointer: &'map str) -> Option<Cow<'map, str>> {
        let mut end = pointer.len();
        loop {
            let prefix = &pointer[..end];
            if let Some(image) = self.entries.get(prefix) {
                let image = image.as_deref()?;
                let tail = &pointer[end..];
                return Some(if tail.is_empty() {
                    Cow::Borrowed(image)
                } else {
                    Cow::Owned(format!("{image}{tail}"))
                });
            }
            let Some(separator) = prefix.rfind('/') else {
                return Some(Cow::Borrowed(pointer));
            };
            end = separator;
        }
    }
}

#[cfg(test)]
mod tests;
