use std::borrow::Cow;
use std::collections::BTreeMap;

/// How a matched prefix carries the rest of a pointer to the Swagger 2.0 document.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Mode {
    /// The unmatched tail is appended to the origin, for a subtree copied key for key.
    Prefix,
    /// The tail is dropped, for a node the converter synthesized or renamed: everything under it maps to its nearest 2.0 ancestor.
    Ancestor,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Entry {
    pub(crate) origin: String,
    pub(crate) mode: Mode,
}

/// Maps JSON Pointers into a converted OpenAPI 3.0 tree back to the Swagger 2.0 document they came from.
///
/// Keys and origins are escaped pointers, matched on whole tokens with the longest prefix winning, so `/components/schemas/a~1b` never matches the prefix `/components/schemas/a`.
/// A pointer no entry covers maps to itself, which is the root entry `""` to `""` in `Prefix` mode: every subtree the converter copies unchanged keeps its pointer.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct PointerMap {
    entries: BTreeMap<String, Entry>,
}

impl PointerMap {
    /// Records that the 3.0 subtree at `prefix` came from the 2.0 node at `origin`, replacing any entry for the same prefix.
    pub(crate) fn insert(&mut self, prefix: String, origin: String, mode: Mode) {
        self.entries.insert(prefix, Entry { origin, mode });
    }

    /// Maps every 3.0 pointer whose origin is the 2.0 node at `origin`, or lies inside it, to that node itself, whatever lies below it, for a node copied from another document, which no pointer into this document can name.
    pub(crate) fn clamp(&mut self, origin: &str) {
        for entry in self.entries.values_mut() {
            if entry
                .origin
                .strip_prefix(origin)
                .is_some_and(|tail| tail.is_empty() || tail.starts_with('/'))
            {
                origin.clone_into(&mut entry.origin);
                entry.mode = Mode::Ancestor;
            }
        }
    }

    /// Whether the map holds no entry, so every pointer maps to itself.
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns the 2.0 pointer for a 3.0 pointer, allocating only when a tail is appended to a moved prefix.
    pub(crate) fn origin<'map>(&'map self, pointer: &'map str) -> Cow<'map, str> {
        let mut end = pointer.len();
        loop {
            let prefix = &pointer[..end];
            if let Some(entry) = self.entries.get(prefix) {
                let tail = &pointer[end..];
                return match entry.mode {
                    Mode::Prefix if !tail.is_empty() => {
                        Cow::Owned(format!("{}{tail}", entry.origin))
                    }
                    Mode::Prefix | Mode::Ancestor => Cow::Borrowed(&entry.origin),
                };
            }
            let Some(separator) = prefix.rfind('/') else {
                return Cow::Borrowed(pointer);
            };
            end = separator;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Mode, PointerMap};

    fn map(rows: &[(&str, &str, Mode)]) -> PointerMap {
        let mut map = PointerMap::default();
        for (prefix, origin, mode) in rows {
            map.insert((*prefix).to_owned(), (*origin).to_owned(), *mode);
        }
        map
    }

    #[test]
    fn the_longest_matching_prefix_wins() {
        let map = map(&[
            ("/components/schemas/Pet", "/definitions/Pet", Mode::Prefix),
            (
                "/components/schemas/Pet/nullable",
                "/definitions/Pet/x-nullable",
                Mode::Ancestor,
            ),
        ]);

        assert_eq!(
            map.origin("/components/schemas/Pet/nullable"),
            "/definitions/Pet/x-nullable"
        );
        assert_eq!(
            map.origin("/components/schemas/Pet/properties/id"),
            "/definitions/Pet/properties/id"
        );
    }

    #[test]
    fn prefix_appends_the_tail_and_ancestor_drops_it() {
        let map = map(&[
            ("/components/schemas/Pet", "/definitions/Pet", Mode::Prefix),
            ("/openapi", "/swagger", Mode::Ancestor),
        ]);

        assert_eq!(
            map.origin("/components/schemas/Pet/items/maximum"),
            "/definitions/Pet/items/maximum"
        );
        assert_eq!(map.origin("/components/schemas/Pet"), "/definitions/Pet");
        assert_eq!(map.origin("/openapi/deeper/still"), "/swagger");
        assert_eq!(map.origin("/openapi"), "/swagger");
    }

    #[test]
    fn prefixes_match_whole_tokens_only() {
        let map = map(&[("/components/schemas/a", "/definitions/a", Mode::Prefix)]);

        assert_eq!(
            map.origin("/components/schemas/ab/type"),
            "/components/schemas/ab/type"
        );
        assert_eq!(
            map.origin("/components/schemas/a~1b"),
            "/components/schemas/a~1b"
        );
        assert_eq!(
            map.origin("/components/schemas/a/type"),
            "/definitions/a/type"
        );
    }

    #[test]
    fn escaped_tokens_match_as_written() {
        let map = map(&[
            (
                "/components/schemas/a~1b",
                "/definitions/a~1b",
                Mode::Prefix,
            ),
            ("/components/schemas/a~0", "/definitions/a~0", Mode::Prefix),
        ]);

        assert_eq!(
            map.origin("/components/schemas/a~1b/properties/~0k"),
            "/definitions/a~1b/properties/~0k"
        );
        assert_eq!(map.origin("/components/schemas/a~0"), "/definitions/a~0");
        assert_eq!(
            map.origin("/components/schemas/a~0b"),
            "/components/schemas/a~0b"
        );
    }

    #[test]
    fn a_pointer_no_entry_covers_maps_to_itself() {
        let map = map(&[("/components/schemas/Pet", "/definitions/Pet", Mode::Prefix)]);

        assert_eq!(map.origin("/info/title"), "/info/title");
        assert_eq!(map.origin("/components"), "/components");
        assert_eq!(map.origin(""), "");
    }

    #[test]
    fn clamping_a_node_maps_every_pointer_from_it_or_inside_it_to_the_node_itself() {
        let mut map = map(&[
            (
                "/paths/~1a/get/parameters/0",
                "/paths/~1a/get/parameters/1",
                Mode::Prefix,
            ),
            (
                "/paths/~1a/get/parameters/0/schema",
                "/paths/~1a/get/parameters/1",
                Mode::Prefix,
            ),
            (
                "/paths/~1a/get/parameters/0/schema/nullable",
                "/paths/~1a/get/parameters/1/x-nullable",
                Mode::Ancestor,
            ),
            (
                "/paths/~1a/get/parameters/1",
                "/paths/~1a/get/parameters/10",
                Mode::Prefix,
            ),
        ]);

        map.clamp("/paths/~1a/get/parameters/1");

        assert_eq!(
            [
                "/paths/~1a/get/parameters/0/schema/items",
                "/paths/~1a/get/parameters/0/schema/nullable",
                "/paths/~1a/get/parameters/0/name",
                "/paths/~1a/get/parameters/1/schema",
            ]
            .map(|pointer| map.origin(pointer).into_owned()),
            [
                "/paths/~1a/get/parameters/1",
                "/paths/~1a/get/parameters/1",
                "/paths/~1a/get/parameters/1",
                "/paths/~1a/get/parameters/10/schema",
            ]
        );
    }
}
