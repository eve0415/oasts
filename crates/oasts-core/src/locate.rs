//! Source positions for diagnostics that name their node by JSON Pointer.
//!
//! Documents are parsed into trees that keep no spans, so a diagnostic raised after loading knows which node it is about but not where that node is written.
//! [`Locator`] re-reads the text of each document that has such a diagnostic and resolves every pointer wanted in it in one pass, descending only into the subtrees some wanted pointer still names.
//!
//! A position is where the node the pointer names starts: for an object member, its value rather than its key, and for a block YAML mapping, its first key.
//! Lines and columns are 1-based, and a column counts Unicode scalar values.
//! A pointer that names nothing in the text, or one that passes through a YAML alias, gets no position.

use core::fmt::NumBuffer;

use std::borrow::Cow;
use std::path::PathBuf;

use foldhash::{HashMap, HashMapExt};
use sha2::{Digest, Sha256};
use yaml_rust2::parser::{Event, Parser};
use yaml_rust2::scanner::{Marker, ScanError, TScalarStyle};

use crate::diag::Diagnostic;
use crate::loader::{Document, DocumentLocation, document_byte_len};
use crate::source::{DocumentSource, SourceHandle};

/// A one-based line and column.
type Position = (u32, u32);

/// Where to read each local document of a graph again, and the length and digest its bytes had when it was loaded.
///
/// Holding the path rather than the bytes keeps a compile that reports nothing at the memory it had; a document whose bytes changed since it was loaded, or one that was retrieved over the network, gets no positions.
#[derive(Debug)]
pub(crate) struct Locator {
    source: SourceHandle,
    documents: Vec<LocatedDocument>,
}

#[derive(Debug)]
struct LocatedDocument {
    source_id: Box<str>,
    path: PathBuf,
    byte_len: u64,
    sha256: [u8; 32],
}

impl Locator {
    pub(crate) fn new<'a>(
        source: &SourceHandle,
        documents: impl IntoIterator<Item = &'a Document>,
    ) -> Self {
        let documents = documents
            .into_iter()
            .filter_map(|document| match &document.location {
                DocumentLocation::File(path) => Some(LocatedDocument {
                    source_id: document.source_id.as_str().into(),
                    path: path.clone(),
                    byte_len: document.byte_len,
                    sha256: document.sha256,
                }),
                DocumentLocation::Remote(_) => None,
            })
            .collect();
        Self {
            source: source.clone(),
            documents,
        }
    }

    /// Fills the line and column of every diagnostic that names a node of a known document by pointer and has no position yet.
    pub(crate) fn locate(&self, diagnostics: &mut [Diagnostic]) {
        let by_source = self
            .documents
            .iter()
            .enumerate()
            .map(|(index, document)| (&*document.source_id, index))
            .collect::<HashMap<_, _>>();
        let mut wanted = vec![Vec::new(); self.documents.len()];
        for (index, diagnostic) in diagnostics.iter().enumerate() {
            if let Some(&document) =
                unlocated_source(diagnostic).and_then(|source_id| by_source.get(source_id))
            {
                wanted[document].push(index);
            }
        }
        for (document, wanted) in self.documents.iter().zip(wanted) {
            if wanted.is_empty() {
                continue;
            }
            // The loader's own gates again: only a regular file of the length that was loaded is read, so a file swapped for a pipe or for a larger one is never opened or buffered.
            let unchanged = self.source.is_document(&document.path)
                && document_byte_len(&self.source, &document.path, &document.source_id)
                    .is_ok_and(|byte_len| byte_len == document.byte_len);
            let raw = unchanged
                .then(|| self.source.read(&document.path).ok())
                .flatten();
            if let Some(raw) = raw.filter(|raw| Sha256::digest(raw).as_slice() == document.sha256) {
                resolve(&raw, diagnostics, &wanted);
            }
        }
    }
}

/// The document a diagnostic names a node of by pointer, when it has no position yet.
fn unlocated_source(diagnostic: &Diagnostic) -> Option<&str> {
    diagnostic
        .source_id
        .as_deref()
        .filter(|_| diagnostic.line.is_none() && diagnostic.json_pointer.is_some())
}

/// Fills the position of every diagnostic that names a node of document `source_id`, whose bytes are `raw`, by pointer and has none yet.
pub(crate) fn locate_in(raw: &[u8], source_id: &str, diagnostics: &mut [Diagnostic]) {
    let wanted = diagnostics
        .iter()
        .enumerate()
        .filter(|(_, diagnostic)| unlocated_source(diagnostic) == Some(source_id))
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    resolve(raw, diagnostics, &wanted);
}

/// Fills the position of each diagnostic `wanted` names, all of which name a node of the document whose bytes are `raw`.
fn resolve(raw: &[u8], diagnostics: &mut [Diagnostic], wanted: &[usize]) {
    let Ok(text) = std::str::from_utf8(raw) else {
        return;
    };
    let positions = positions(
        text,
        wanted.iter().map(|&index| {
            diagnostics[index]
                .json_pointer
                .as_deref()
                .unwrap_or_default()
        }),
    );
    for (&index, position) in wanted.iter().zip(positions) {
        if let Some((line, col)) = position {
            diagnostics[index].line = Some(line);
            diagnostics[index].col = Some(col);
        }
    }
}

/// Resolves each pointer to the position of the node it names in `text`, in one pass over it.
fn positions<'p>(text: &str, pointers: impl Iterator<Item = &'p str>) -> Vec<Option<Position>> {
    let text = text.trim_prefix('\u{feff}');
    let tokens = pointers.map(pointer_tokens).collect::<Vec<_>>();
    let candidates = (0..tokens.len())
        .filter(|&index| tokens[index].is_some())
        .collect::<Vec<_>>();
    let mut walk = Walk {
        tokens: &tokens,
        found: vec![None; tokens.len()],
    };
    // A document that opens with a bracket is read as JSON, which a YAML parser reads too slowly and rejects in places, such as a tab after a colon. One that only looks like JSON, such as a YAML flow mapping with a plain key, falls back to YAML.
    let json = text
        .trim_start_matches([' ', '\t', '\r', '\n'])
        .starts_with(['{', '[']);
    if !(json && walk.json(text, &candidates).is_some()) {
        walk.found.fill(None);
        // A scan error only ends the walk early: what was found before it is where the document says.
        let _ = walk.yaml(text, &candidates);
    }
    walk.found
}

/// The unescaped reference tokens of a JSON Pointer, or `None` for a string that is not one.
fn pointer_tokens(pointer: &str) -> Option<Vec<Cow<'_, str>>> {
    if pointer.is_empty() {
        return Some(Vec::new());
    }
    let rest = pointer.strip_prefix('/')?;
    Some(
        rest.split('/')
            .map(|token| {
                if token.contains('~') {
                    Cow::Owned(token.replace("~1", "/").replace("~0", "~"))
                } else {
                    Cow::Borrowed(token)
                }
            })
            .collect(),
    )
}

struct Walk<'t, 'p> {
    tokens: &'t [Option<Vec<Cow<'p, str>>>],
    found: Vec<Option<Position>>,
}

/// The candidates that go below one container, keyed by the token that names their next step, so each member or element finds its own in one lookup however many pointers pass through.
type Children<'t> = HashMap<&'t str, Vec<usize>>;

impl<'t> Walk<'t, '_> {
    /// Records `position` for the candidates that end at `depth` and returns the ones that go deeper.
    ///
    /// Candidates are only ever pointers whose tokens parsed.
    fn arrive(&mut self, candidates: &[usize], depth: usize, position: Position) -> Vec<usize> {
        let mut deeper = Vec::new();
        for &index in candidates {
            if self.tokens[index].as_deref().map_or(0, <[_]>::len) == depth {
                self.found[index] = Some(position);
            } else {
                deeper.push(index);
            }
        }
        deeper
    }

    /// Groups the candidates that go below a container by their token at `depth`.
    fn children(&self, deeper: &[usize], depth: usize) -> Children<'t> {
        let tokens = self.tokens;
        let mut children = Children::new();
        let named = deeper
            .iter()
            .filter_map(|&index| Some((tokens[index].as_deref()?.get(depth)?, index)));
        for (token, index) in named {
            children.entry(token.as_ref()).or_default().push(index);
        }
        children
    }

    fn json(&mut self, text: &str, candidates: &[usize]) -> Option<()> {
        let mut scanner = JsonScanner {
            text,
            bytes: text.as_bytes(),
            at: 0,
            line: 1,
            line_start: 0,
            counted_to: 0,
            counted: 0,
        };
        self.json_value(&mut scanner, candidates, 0)
    }

    fn json_value(
        &mut self,
        scanner: &mut JsonScanner<'_>,
        candidates: &[usize],
        depth: usize,
    ) -> Option<()> {
        scanner.whitespace();
        let deeper = self.arrive(candidates, depth, scanner.position());
        if deeper.is_empty() {
            return scanner.skip_value();
        }
        let children = self.children(&deeper, depth);
        match scanner.peek()? {
            b'{' => {
                scanner.at += 1;
                scanner.whitespace();
                if scanner.peek()? == b'}' {
                    scanner.at += 1;
                    return Some(());
                }
                loop {
                    scanner.whitespace();
                    let key = scanner.key()?;
                    scanner.whitespace();
                    scanner.expect(b':')?;
                    if let Some(next) = children.get(&*key) {
                        self.json_value(scanner, next, depth + 1)?;
                    } else {
                        scanner.whitespace();
                        scanner.skip_value()?;
                    }
                    scanner.whitespace();
                    match scanner.peek()? {
                        b',' => scanner.at += 1,
                        b'}' => {
                            scanner.at += 1;
                            return Some(());
                        }
                        _ => return None,
                    }
                }
            }
            b'[' => {
                scanner.at += 1;
                scanner.whitespace();
                if scanner.peek()? == b']' {
                    scanner.at += 1;
                    return Some(());
                }
                let mut buffer = NumBuffer::new();
                let mut index = 0_usize;
                loop {
                    if let Some(next) = children.get(index.format_into(&mut buffer)) {
                        self.json_value(scanner, next, depth + 1)?;
                    } else {
                        scanner.whitespace();
                        scanner.skip_value()?;
                    }
                    scanner.whitespace();
                    match scanner.peek()? {
                        b',' => scanner.at += 1,
                        b']' => {
                            scanner.at += 1;
                            return Some(());
                        }
                        _ => return None,
                    }
                    index += 1;
                }
            }
            _ => scanner.skip_value(),
        }
    }

    fn yaml(&mut self, text: &str, candidates: &[usize]) -> Result<(), ScanError> {
        let mut parser = Parser::new_from_str(text);
        loop {
            let (event, mark) = parser.next_token()?;
            match event {
                Event::StreamStart | Event::DocumentStart => {}
                Event::StreamEnd => return Ok(()),
                event => {
                    let node = YamlNode {
                        event,
                        mark,
                        empty_at: None,
                    };
                    let mut text = YamlText {
                        text,
                        byte: 0,
                        chars: 0,
                    };
                    return self.yaml_node(&mut text, &mut parser, node, candidates, 0);
                }
            }
        }
    }

    fn yaml_node(
        &mut self,
        text: &mut YamlText<'_>,
        parser: &mut Parser<std::str::Chars<'_>>,
        node: YamlNode,
        candidates: &[usize],
        depth: usize,
    ) -> Result<(), ScanError> {
        let YamlNode {
            event,
            mark,
            empty_at,
        } = node;
        match event {
            Event::MappingStart(..) => {
                let (mut key, mut key_mark) = parser.next_token()?;
                // A block mapping's start event is marked after its first key, so the first key is where it starts; a flow mapping's is marked at its brace.
                let start = if key_mark.index() < mark.index() {
                    key_mark
                } else {
                    mark
                };
                let deeper = self.arrive(candidates, depth, yaml_position(start));
                let children = self.children(&deeper, depth);
                loop {
                    let next = match &key {
                        Event::MappingEnd => return Ok(()),
                        Event::Scalar(name, ..) => children.get(name.as_str()),
                        other => {
                            skip_yaml(parser, other)?;
                            None
                        }
                    };
                    let (value, value_mark) = parser.next_token()?;
                    if let Some(next) = next {
                        let node = YamlNode {
                            event: value,
                            mark: value_mark,
                            empty_at: Some(yaml_position(key_mark)),
                        };
                        self.yaml_node(text, parser, node, next, depth + 1)?;
                    } else {
                        skip_yaml(parser, &value)?;
                    }
                    (key, key_mark) = parser.next_token()?;
                }
            }
            Event::SequenceStart(..) => {
                // A block sequence whose first item is itself a sequence shares that item's marker.
                let wraps = matches!(parser.peek()?, (Event::SequenceStart(..), first) if first.index() == mark.index());
                let deeper = self.arrive(candidates, depth, text.sequence_start(mark, wraps));
                let children = self.children(&deeper, depth);
                // An element is named by its index in decimal with no leading zero, the only form RFC 6901 allows, so a token in any other form names nothing.
                let mut buffer = NumBuffer::new();
                for index in 0_usize.. {
                    let (item, item_mark) = parser.next_token()?;
                    if item == Event::SequenceEnd {
                        break;
                    }
                    if let Some(next) = children.get(index.format_into(&mut buffer)) {
                        let node = YamlNode {
                            event: item,
                            mark: item_mark,
                            empty_at: None,
                        };
                        self.yaml_node(text, parser, node, next, depth + 1)?;
                    } else {
                        skip_yaml(parser, &item)?;
                    }
                }
                Ok(())
            }
            // An empty node has no text of its own, and its event is marked at whatever token follows it, often on a later line, so an empty mapping value is placed at its key and an empty sequence item nowhere.
            Event::Scalar(value, TScalarStyle::Plain, ..) if value.is_empty() => {
                if let Some(position) = empty_at {
                    self.arrive(candidates, depth, position);
                }
                Ok(())
            }
            Event::Scalar(_, TScalarStyle::Literal | TScalarStyle::Folded, ..) => {
                self.arrive(candidates, depth, text.block_scalar_start(mark));
                Ok(())
            }
            _ => {
                self.arrive(candidates, depth, yaml_position(mark));
                Ok(())
            }
        }
    }
}

/// A YAML node's opening event, and where it counts as being when it turns out empty.
struct YamlNode {
    event: Event,
    mark: Marker,
    empty_at: Option<Position>,
}

/// A yaml-rust2 marker as a one-based position: its lines count from 1 and its columns from 0, both in characters.
fn yaml_position(mark: Marker) -> Position {
    let line = u32::try_from(mark.line()).unwrap_or(u32::MAX);
    let col = u32::try_from(mark.col()).unwrap_or(u32::MAX);
    (line, col.saturating_add(1))
}

/// A YAML text, with a cursor from yaml-rust2's marker offsets, which count characters, to byte offsets.
///
/// Markers are asked about in document order, the order the parser reports nodes in, so the cursor only moves forward and the whole walk steps over each character of the text once, however long its lines are.
struct YamlText<'a> {
    text: &'a str,
    byte: usize,
    chars: usize,
}

impl YamlText<'_> {
    /// The byte offset of the character `mark` is at.
    fn byte_at(&mut self, mark: Marker) -> usize {
        let (bytes, chars) = self.text[self.byte..]
            .chars()
            .take(mark.index().saturating_sub(self.chars))
            .fold((0, 0), |(bytes, chars), char| {
                (bytes + char.len_utf8(), chars + 1)
            });
        self.byte += bytes;
        self.chars += chars;
        self.byte
    }

    /// Where a sequence starts.
    ///
    /// yaml-rust2 marks a flow sequence at its bracket and an indented block sequence at its first dash, but a block sequence written at its key's own indentation at its first item, after the dash and any comment or line break that follows it, and at the same marker as that item when the item is a sequence too (`wraps`).
    fn sequence_start(&mut self, mark: Marker, wraps: bool) -> Position {
        let at = self.byte_at(mark);
        let own = !wraps
            && match &self.text.as_bytes()[at..] {
                [b'[', ..] | [b'-'] => true,
                [b'-', next, ..] => next.is_ascii_whitespace(),
                _ => false,
            };
        let dash = (!own).then(|| self.dash_before(at, mark)).flatten();
        dash.unwrap_or_else(|| yaml_position(mark))
    }

    /// Where a block scalar starts: at its `|` or `>` indicator, while yaml-rust2 marks it at its first line of content, or at the next token when it has none.
    fn block_scalar_start(&mut self, mark: Marker) -> Position {
        let at = self.byte_at(mark);
        let header = self.text[..at].trim_end();
        let crossed = self.text[header.len()..at].matches('\n').count();
        let row = &header[header.rfind('\n').map_or(0, |newline| newline + 1)..];
        // The indicator is the first `|` or `>` followed only by indentation and chomping indicators, then blanks and an optional comment.
        let indicator = row
            .match_indices(['|', '>'])
            .find(|&(index, _)| {
                let rest = row[index + 1..].trim_start_matches([
                    '+', '-', '0', '1', '2', '3', '4', '5', '6', '7', '8', '9',
                ]);
                let comment = rest.trim_start();
                rest.is_empty()
                    || rest.starts_with([' ', '\t'])
                        && (comment.is_empty() || comment.starts_with('#'))
            })
            .map_or(row.len(), |(index, _)| index);
        let line = yaml_position(mark)
            .0
            .saturating_sub(u32::try_from(crossed).unwrap_or(u32::MAX));
        let col = row[..indicator].chars().count().saturating_add(1);
        (line, u32::try_from(col).unwrap_or(u32::MAX))
    }

    /// The position of the dash a block sequence item at byte `at` follows, looking back across blanks, comments and line breaks.
    ///
    /// Only blanks are crossed on the marker's own line unless the marker ends it, so a long line is never rescanned.
    fn dash_before(&self, at: usize, mark: Marker) -> Option<Position> {
        let line = yaml_position(mark).0;
        let code = self.text[..at].trim_end_matches([' ', '\t']);
        let blanks = at - code.len();
        if code.ends_with('-') && code[..code.len() - 1].ends_with(['\n', ' ', '\t']) || code == "-"
        {
            let col = mark.col().saturating_sub(blanks);
            return Some((line, u32::try_from(col).unwrap_or(u32::MAX)));
        }
        let ends_line = matches!(self.text.as_bytes().get(at), None | Some(b'\n' | b'\r'));
        if !(ends_line || code.is_empty() || code.ends_with('\n')) {
            return None;
        }
        let mut end = at;
        let mut line = line;
        loop {
            let start = self.text[..end]
                .rfind('\n')
                .map_or(0, |newline| newline + 1);
            let row = &self.text[start..end];
            let comment = row
                .match_indices('#')
                .find(|&(hash, _)| hash == 0 || row[..hash].ends_with([' ', '\t']))
                .map_or(row.len(), |(hash, _)| hash);
            let code = row[..comment].trim_end();
            if let Some(before) = code.strip_suffix('-')
                && (before.is_empty() || before.ends_with([' ', '\t']))
            {
                let col = before.chars().count().saturating_add(1);
                return Some((line, u32::try_from(col).unwrap_or(u32::MAX)));
            }
            if !code.trim_start().is_empty() || start == 0 {
                return None;
            }
            end = start - 1;
            line = line.saturating_sub(1);
        }
    }
}

/// Consumes the rest of the node `event` opened.
fn skip_yaml(parser: &mut Parser<std::str::Chars<'_>>, event: &Event) -> Result<(), ScanError> {
    let mut open = usize::from(matches!(
        event,
        Event::MappingStart(..) | Event::SequenceStart(..)
    ));
    while open > 0 {
        match parser.next_token()?.0 {
            Event::MappingStart(..) | Event::SequenceStart(..) => open += 1,
            Event::MappingEnd | Event::SequenceEnd => open -= 1,
            _ => {}
        }
    }
    Ok(())
}

/// A cursor over JSON text that counts lines as it goes.
struct JsonScanner<'a> {
    text: &'a str,
    bytes: &'a [u8],
    at: usize,
    line: u32,
    line_start: usize,
    /// The byte offset in the current line up to which `counted` characters have been counted, so a long line such as a minified document's only one is counted once rather than from its start at every node.
    counted_to: usize,
    counted: usize,
}

impl<'a> JsonScanner<'a> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    fn expect(&mut self, byte: u8) -> Option<()> {
        (self.peek()? == byte).then(|| self.at += 1)
    }

    /// Steps over the line break at the cursor: a line feed, a carriage return, or the two together, as yaml-rust2 counts them.
    fn line_break(&mut self) {
        let carriage_return = self.peek() == Some(b'\r');
        self.at += 1;
        if carriage_return && self.peek() == Some(b'\n') {
            self.at += 1;
        }
        self.line = self.line.saturating_add(1);
        self.line_start = self.at;
    }

    fn whitespace(&mut self) {
        while let Some(byte) = self.peek() {
            match byte {
                b' ' | b'\t' => self.at += 1,
                b'\r' | b'\n' => self.line_break(),
                _ => return,
            }
        }
    }

    fn position(&mut self) -> Position {
        if self.counted_to < self.line_start {
            self.counted_to = self.line_start;
            self.counted = 0;
        }
        self.counted += self
            .text
            .get(self.counted_to..self.at)
            .map_or(0, |run| run.chars().count());
        self.counted_to = self.at;
        (
            self.line,
            u32::try_from(self.counted)
                .unwrap_or(u32::MAX)
                .saturating_add(1),
        )
    }

    /// Reads the string at the cursor and returns its raw contents, escapes and all.
    fn raw_string(&mut self) -> Option<&'a str> {
        self.expect(b'"')?;
        let start = self.at;
        loop {
            match self.peek()? {
                b'"' => break,
                b'\\' => self.at += 2,
                _ => self.at += 1,
            }
        }
        let raw = self.text.get(start..self.at)?;
        self.at += 1;
        Some(raw)
    }

    /// Reads an object key, decoding it only when it holds an escape.
    fn key(&mut self) -> Option<Cow<'a, str>> {
        let start = self.at;
        let raw = self.raw_string()?;
        if !raw.contains('\\') {
            return Some(Cow::Borrowed(raw));
        }
        let quoted = self.text.get(start..self.at)?;
        serde_json::from_str::<String>(quoted).ok().map(Cow::Owned)
    }

    /// Steps over the value at the cursor without looking inside it.
    fn skip_value(&mut self) -> Option<()> {
        let mut open = 0_usize;
        loop {
            match self.peek()? {
                b'"' => {
                    self.raw_string()?;
                }
                b'{' | b'[' => {
                    open += 1;
                    self.at += 1;
                }
                b'}' | b']' => {
                    open = open.checked_sub(1)?;
                    self.at += 1;
                }
                b'\r' | b'\n' => self.line_break(),
                b',' if open == 0 => return Some(()),
                _ => self.at += 1,
            }
            if open == 0 && self.at_value_end() {
                return Some(());
            }
        }
    }

    /// Whether the cursor has left the value it was on, at a separator, a closing bracket of the enclosing container, whitespace, or the end of the text.
    fn at_value_end(&self) -> bool {
        self.peek()
            .is_none_or(|byte| matches!(byte, b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n'))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use url::Url;

    use super::*;
    use crate::loader::{DocId, DocumentOrigin};
    use crate::source::MemorySource;

    fn resolve(text: &str, pointers: &[&str]) -> Vec<Option<Position>> {
        positions(text, pointers.iter().copied())
    }

    const YAML: &str = "\
openapi: 3.1.0
paths:
  /api/v1/users/me:
    get:
      parameters:
        - in: query
          name: limit
        - name: Origin
          in: header
      responses:
        '200': {description: ok}
";

    #[test]
    fn yaml_pointers_resolve_to_the_node_they_name() {
        assert_eq!(
            resolve(
                YAML,
                &[
                    "",
                    "/openapi",
                    "/paths/~1api~1v1~1users~1me/get/parameters/1",
                    "/paths/~1api~1v1~1users~1me/get/parameters/1/name",
                    "/paths/~1api~1v1~1users~1me/get/parameters",
                    "/paths/~1api~1v1~1users~1me/get/responses/200",
                    "/paths/~1api~1v1~1users~1me/get/responses/200/description",
                ]
            ),
            [
                Some((1, 1)),
                Some((1, 10)),
                Some((8, 11)),
                Some((8, 17)),
                Some((6, 9)),
                Some((11, 16)),
                Some((11, 30)),
            ]
        );
    }

    #[test]
    fn json_pointers_resolve_to_the_node_they_name() {
        let json = "{\n  \"openapi\": \"3.1.0\",\n  \"paths\": {\n    \"/a\": {\"get\": {\n      \"parameters\": [\n\t\t{\"in\":\t\"é\", \"name\": \"x\"},\n        {\"name\": \"Origin\", \"in\": \"header\"}\n      ]}}\n  }\n}\n";
        assert_eq!(
            resolve(
                json,
                &[
                    "",
                    "/openapi",
                    "/paths/~1a/get/parameters/1",
                    "/paths/~1a/get/parameters/1/in",
                    "/paths/~1a/get/parameters/0/name",
                ]
            ),
            [
                Some((1, 1)),
                Some((2, 14)),
                Some((7, 9)),
                Some((7, 34)),
                Some((6, 23)),
            ]
        );
    }

    #[test]
    fn tokens_unescape_tilde_one_before_tilde_zero() {
        let yaml = "a/b: 1\na~b: 2\na~1b: 3\n";
        assert_eq!(
            resolve(yaml, &["/a~1b", "/a~0b", "/a~01b"]),
            [Some((1, 6)), Some((2, 6)), Some((3, 7))]
        );
        let json = "{\"a/b\": 1, \"a~b\": 2, \"a\\u007e1b\": 3}";
        assert_eq!(
            resolve(json, &["/a~1b", "/a~0b", "/a~01b"]),
            [Some((1, 9)), Some((1, 19)), Some((1, 35))]
        );
    }

    #[test]
    fn sequence_tokens_name_indices_only_in_canonical_form() {
        let yaml = "- a\n- b\n- c\n";
        assert_eq!(
            resolve(yaml, &["/2", "/01", "/-", "/3"]),
            [Some((3, 3)), None, None, None]
        );
    }

    #[test]
    fn pointers_that_name_nothing_get_no_position() {
        assert_eq!(
            resolve(YAML, &["/paths/missing", "paths", "/openapi/0"]),
            [None, None, None]
        );
        assert_eq!(resolve("{\"a\": [1]}", &["/a/1", "/b"]), [None, None]);
    }

    #[test]
    fn a_flow_mapping_that_is_not_json_falls_back_to_yaml() {
        assert_eq!(resolve("{a: 1, b: [x, y]}\n", &["/b/1"]), [Some((1, 15))]);
    }

    #[test]
    fn a_byte_order_mark_is_not_a_column() {
        assert_eq!(resolve("\u{feff}a: 1\n", &["/a"]), [Some((1, 4))]);
    }

    #[test]
    fn json_containers_and_scalars_are_stepped_over_whole() {
        let json = "[{}, [], {\"k\": [1, {\"x\": \"a\\\"]}\"}],\n \"v\": null}, true, {\"t\": 2}]";
        assert_eq!(
            resolve(json, &["/0", "/1", "/2/v", "/3", "/4/t", "/0/x", "/1/0"]),
            [
                Some((1, 2)),
                Some((1, 6)),
                Some((2, 7)),
                Some((2, 14)),
                Some((2, 26)),
                None,
                None,
            ]
        );
        assert_eq!(resolve("\"text\"", &["", "/0"]), [Some((1, 1)), None]);
        assert_eq!(resolve("{\"a\": 1}", &["/a/0"]), [None]);
        // A carriage return breaks a line on its own, and once together with a line feed after it.
        assert_eq!(
            resolve(
                "{\"a\": [1,\r2],\r\n\"b\": 2,\r\"c\": [\r3]}",
                &["/b", "/c/0"]
            ),
            [Some((3, 6)), Some((5, 1))]
        );
        // yaml-rust2 refuses a tab after a colon, which JSON allows.
        assert_eq!(resolve("{\"a\":\t1}", &["/a"]), [Some((1, 7))]);
    }

    /// What the JSON scanner alone finds for `pointer`, or `None` when it gives the text up.
    fn json_scan(text: &str, pointer: &str) -> Option<Option<Position>> {
        let tokens = [pointer_tokens(pointer)];
        let mut walk = Walk {
            tokens: &tokens,
            found: vec![None],
        };
        walk.json(text, &[0])?;
        Some(walk.found[0])
    }

    #[test]
    fn the_json_scanner_gives_up_on_text_that_is_not_json() {
        for (json, pointer) in [
            ("{\"a\" 1}", "/a"),
            ("{\"a\": 1 \"b\": 2}", "/a"),
            ("[1 2]", "/1"),
            ("{\"a\": [1}", "/a/0"),
            ("{\"a\": 1", "/b"),
            ("[1, ", "/1"),
            ("{\"\\x\": 1}", "/a"),
            ("{\"a\": \"unterminated", "/b"),
            ("{\"a\": }", "/b"),
        ] {
            assert_eq!(json_scan(json, pointer), None, "{json}");
        }
        assert_eq!(json_scan("{\"a\": 1}", "/a"), Some(Some((1, 7))));
    }

    #[test]
    fn yaml_nodes_without_text_of_their_own() {
        let yaml = "\
p:
- name: Origin
- - x
  - y
- [a]
n:
m: 1
k: &a {z: 1}
j: *a
? [c]
: v
e: ''
s:
-
- t
";
        assert_eq!(
            resolve(
                yaml,
                &[
                    "/p", "/p/0", "/p/1", "/p/2", "/n", "/m", "/j", "/j/z", "/e", "/s/0", "/s/1",
                ]
            ),
            [
                Some((2, 1)),
                Some((2, 3)),
                Some((3, 3)),
                Some((5, 3)),
                Some((6, 1)),
                Some((7, 4)),
                Some((9, 4)),
                None,
                Some((12, 4)),
                None,
                Some((15, 3)),
            ]
        );
    }

    #[test]
    fn a_block_scalar_starts_at_its_indicator() {
        let yaml = "\
x: |
  hi
y: >-

  folded
  text
z:
  - |+2
      kept
w: |  # a | comment
  a
e: |
f: 1
";
        assert_eq!(
            resolve(yaml, &["/x", "/y", "/z/0", "/w", "/e", "/f"]),
            [
                Some((1, 4)),
                Some((3, 4)),
                Some((8, 5)),
                Some((10, 4)),
                Some((12, 4)),
                Some((13, 4)),
            ]
        );
        assert_eq!(resolve(">\n  text\n", &[""]), [Some((1, 1))]);
    }

    #[test]
    fn a_block_sequence_at_its_keys_indentation_starts_at_its_first_dash() {
        let yaml = "\
args:
- --verbose
p:
- [a]
q:
- # c
  - x
r:
- - y
s:
-
  # note
  name: z
t:
  - [b]
";
        assert_eq!(
            resolve(
                yaml,
                &[
                    "/args", "/p", "/p/0", "/q", "/q/0", "/r", "/r/0", "/s", "/s/0", "/t", "/t/0",
                ]
            ),
            [
                Some((2, 1)),
                Some((4, 1)),
                Some((4, 3)),
                Some((6, 1)),
                Some((7, 3)),
                Some((9, 1)),
                Some((9, 3)),
                Some((11, 1)),
                Some((13, 3)),
                Some((15, 3)),
                Some((15, 5)),
            ]
        );
    }

    #[test]
    fn sequences_on_one_long_line_are_placed_in_linear_time() {
        let count = 10_000;
        let mut yaml = String::from("{paths: {");
        for index in 0..count {
            yaml.push_str(&format!(
                "/p{index}: {{get: {{parameters: [{{name: Origin, in: header}}]}}}}, "
            ));
        }
        yaml.push_str("}}\n");
        let pointers = (0..count)
            .map(|index| format!("/paths/~1p{index}/get/parameters/0"))
            .collect::<Vec<_>>();
        let started = std::time::Instant::now();
        let found = positions(&yaml, pointers.iter().map(String::as_str));
        let elapsed = started.elapsed();
        assert_eq!(
            (found[0], found[count - 1], found.iter().flatten().count()),
            (Some((1, 35)), Some((1, 588_869)), count)
        );
        // Linear work takes well under a second here, and rescanning the line for every sequence takes minutes.
        assert!(
            elapsed < std::time::Duration::from_secs(20),
            "took {elapsed:?}"
        );
    }

    #[test]
    fn a_yaml_scan_error_keeps_what_was_found_before_it() {
        assert_eq!(
            resolve("a: 1\nb: [\nc: 2\n", &["/a", "/c"]),
            [Some((1, 4)), None]
        );
        assert_eq!(resolve("", &[""]), [None]);
    }

    const ENTRY: &str = "/workspace/openapi.yaml";

    fn document(source_id: &str, location: DocumentLocation, text: &str) -> Document {
        Document {
            id: DocId(0),
            location,
            source_id: source_id.to_owned(),
            value: serde_json::Value::Null,
            sha256: Sha256::digest(text).into(),
            byte_len: u64::try_from(text.len()).expect("a test document fits"),
            oas_version: None,
            self_uri: None,
            origin: DocumentOrigin::OpenApi,
        }
    }

    fn unlocated(source_id: &str, pointer: &str) -> Diagnostic {
        Diagnostic::input("OASTS9907", "test")
            .with_source(source_id)
            .with_json_pointer(pointer)
    }

    fn lines_and_cols(diagnostics: &[Diagnostic]) -> Vec<(Option<u32>, Option<u32>)> {
        diagnostics
            .iter()
            .map(|diagnostic| (diagnostic.line, diagnostic.col))
            .collect()
    }

    #[test]
    fn the_locator_reads_each_local_document_whose_bytes_are_unchanged() {
        let mut source = MemorySource::new("/workspace");
        source.insert(ENTRY, b"a: 1\nb: 2\n".to_vec());
        source.insert("/workspace/edited.yaml", b"b: 2\n".to_vec());
        source.insert("/workspace/swapped.yaml", b"c: 3\n".to_vec());
        let documents = [
            document(
                "workspace/openapi.yaml",
                DocumentLocation::File(ENTRY.into()),
                "a: 1\nb: 2\n",
            ),
            document(
                "workspace/edited.yaml",
                DocumentLocation::File("/workspace/edited.yaml".into()),
                "a: 1\nb: 2\n",
            ),
            document(
                "workspace/swapped.yaml",
                DocumentLocation::File("/workspace/swapped.yaml".into()),
                "b: 2\n",
            ),
            document(
                "workspace/gone.yaml",
                DocumentLocation::File("/workspace/gone.yaml".into()),
                "b: 2\n",
            ),
            document(
                "remote.yaml",
                DocumentLocation::Remote(Url::parse("https://example.com/b.yaml").expect("URL")),
                "b: 2\n",
            ),
            document(
                "workspace/quiet.yaml",
                DocumentLocation::File("/workspace/quiet.yaml".into()),
                "b: 2\n",
            ),
        ];
        let locator = Locator::new(&SourceHandle::Shared(Arc::new(source)), &documents);
        assert_eq!(
            locator
                .documents
                .iter()
                .map(|document| &*document.source_id)
                .collect::<Vec<_>>(),
            [
                "workspace/openapi.yaml",
                "workspace/edited.yaml",
                "workspace/swapped.yaml",
                "workspace/gone.yaml",
                "workspace/quiet.yaml",
            ]
        );
        let mut diagnostics = [
            unlocated("workspace/openapi.yaml", "/b"),
            unlocated("workspace/openapi.yaml", "/a").with_location(7, 7),
            Diagnostic::input("OASTS9907", "no pointer").with_source("workspace/openapi.yaml"),
            unlocated("workspace/edited.yaml", "/b"),
            unlocated("workspace/swapped.yaml", "/b"),
            unlocated("workspace/gone.yaml", "/b"),
            unlocated("remote.yaml", "/b"),
        ];
        locator.locate(&mut diagnostics);
        assert_eq!(
            lines_and_cols(&diagnostics),
            [
                (Some(2), Some(4)),
                (Some(7), Some(7)),
                (None, None),
                (None, None),
                (None, None),
                (None, None),
                (None, None),
            ]
        );
    }

    #[test]
    fn a_document_swapped_for_a_pipe_is_not_read() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("openapi.yaml");
        std::fs::write(&path, "a: 1\n").expect("document");
        let documents = [document(
            "workspace/openapi.yaml",
            DocumentLocation::File(path.clone()),
            "a: 1\n",
        )];
        let locator = Locator::new(&SourceHandle::Fs, &documents);
        std::fs::remove_file(&path).expect("document removed");
        let status = std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .expect("mkfifo runs");
        assert!(status.success());
        let mut diagnostics = [unlocated("workspace/openapi.yaml", "/a")];
        locator.locate(&mut diagnostics);
        assert_eq!(lines_and_cols(&diagnostics), [(None, None)]);
    }

    #[test]
    fn diagnostics_are_matched_to_documents_in_linear_time() {
        let count = 60_000;
        let documents = (0..count)
            .map(|index| LocatedDocument {
                source_id: format!("workspace/{index}.yaml").into(),
                path: format!("/workspace/{index}.yaml").into(),
                byte_len: 0,
                sha256: [0; 32],
            })
            .collect();
        let locator = Locator {
            source: SourceHandle::Shared(Arc::new(MemorySource::new("/workspace"))),
            documents,
        };
        let mut diagnostics = (0..count)
            .map(|index| unlocated(&format!("workspace/{index}.yaml"), "/a"))
            .collect::<Vec<_>>();
        let started = std::time::Instant::now();
        locator.locate(&mut diagnostics);
        let elapsed = started.elapsed();
        assert_eq!(lines_and_cols(&diagnostics), vec![(None, None); count]);
        // Matching by source id takes milliseconds here, and checking every diagnostic against every document takes many seconds.
        assert!(
            elapsed < std::time::Duration::from_secs(5),
            "took {elapsed:?}"
        );
    }

    #[test]
    fn bytes_that_are_not_utf_8_locate_nothing() {
        let mut diagnostics = [unlocated("doc", "")];
        locate_in(b"\xff: 1\n", "doc", &mut diagnostics);
        assert_eq!(lines_and_cols(&diagnostics), [(None, None)]);
        locate_in(b"a: 1\n", "doc", &mut diagnostics);
        assert_eq!(lines_and_cols(&diagnostics), [(Some(1), Some(1))]);
    }
}
