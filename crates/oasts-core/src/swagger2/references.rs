//! `$ref`s in a Swagger 2.0 document: rewriting the same-document ones whose target moved, and finding the ones to another document that stand where Swagger 2.0 allows no reference.

use std::collections::BTreeSet;

use serde_json::{Map, Value};

use super::Converter;
use super::parameters::{decoded_tokens, is_method};
use super::pointer_map::Mode;
use super::schema::{FileFormat, SchemaMember, schema_member};
use crate::diag::Severity;
use crate::loader::{
    CODE_POINTER, WalkContext, array_child_context, child_context, evaluate_pointer,
    percent_decode, push_pointer_index, push_pointer_token, unescape_pointer_token_borrowed,
    validate_pointer,
};

impl<'doc> Converter<'doc> {
    /// The 2.0 node a same-document `$ref` names, resolved as the loader resolves it; `None` for a reference to another document, to the whole document, to an anchor, or to nothing.
    pub(crate) fn local_target(&self, reference: &str) -> Option<&'doc Value> {
        local_node(self.root, reference).map(|(_, node)| node)
    }

    /// The node a same-document `$ref` names, as [`Converter::local_target`] resolves it, with its percent-decoded, still escaped pointer.
    pub(crate) fn local_reference(&self, reference: &str) -> Option<(String, &'doc Value)> {
        local_node(self.root, reference)
    }

    /// Reports a same-document `$ref` whose target the 2.0 document lacks as the loader reports it, at the pointer it names, and says whether it did, so the caller drops the reference: left in place, it would resolve against the converted tree, possibly to another node.
    pub(crate) fn report_missing_target(&mut self, reference: &str) -> bool {
        if self.is_fragment() {
            return false;
        }
        let Some(pointer) = missing_target(self.root, reference) else {
            return false;
        };
        self.push_swagger_diagnostic(
            CODE_POINTER,
            Severity::Error,
            format!("JSON Pointer '{pointer}' does not resolve"),
            &pointer,
        );
        true
    }

    /// The rewritten form of a same-document `$ref` whose target moved, or `None` to keep it as written.
    ///
    /// A reference is rewritten only when its whole target exists in the 2.0 document, so an unresolvable one keeps the pointer the user wrote for the loader to report.
    /// The longest moved prefix in [`Converter::reference_prefixes`] is replaced, and the rest of the fragment keeps its bytes as written, escapes and percent-encoding included.
    pub(crate) fn rewrite_reference(&self, reference: &str) -> Option<String> {
        let tokens = reference.strip_prefix("#/")?;
        let mut decoded = String::with_capacity(tokens.len() + 1);
        let mut end = 1;
        let mut replaced = None;
        for token in tokens.split('/') {
            end += 1 + token.len();
            decoded.push('/');
            decoded.push_str(&percent_decode(token).ok()?);
            if let Some(prefix) = self.reference_prefixes.get(&decoded) {
                replaced = Some((prefix, end));
            }
        }
        let (prefix, end) = replaced?;
        self.local_target(reference)?;
        Some(format!("#{prefix}{}", &reference[end..]))
    }
}

impl Converter<'_> {
    /// Converts, where the 3.0 tree holds it, each same-document target a schema position refers to that the conversion copied as data under an extension, such as `#/x-shared/B`, since the loader walks it as a schema where the reference stands.
    ///
    /// A target anywhere else was converted where it stands already, or lies under an example, a `default` or an `enum`, which the parser reads as data too, so it is left alone.
    /// So is a target the parser also reads another way: one that shares its node with a non-schema target, data inside another converted target, and one inside a converted `parameters` list that its reference cannot follow, since the list's indices shift.
    pub(super) fn convert_targets(&mut self, targets: &[Target<'_>], document: &mut Value) {
        let candidates = targets
            .iter()
            .filter(|target| {
                target.position == Position::CopiedSchema
                    && descend(self.root, &target.pointer).extension
            })
            .collect::<Vec<_>>();
        for target in &candidates {
            let shared = targets.iter().any(|other| {
                other.position != Position::CopiedSchema
                    && other.position != Position::Schema
                    && overlaps(&other.pointer, &target.pointer)
            });
            let inside_data = candidates.iter().any(|outer| {
                target
                    .pointer
                    .strip_prefix(outer.pointer.as_str())
                    .filter(|tail| tail.starts_with('/'))
                    .is_some_and(|tail| is_data_within(outer.node, tail))
            });
            let shifted = self.rewrite_reference(target.reference).is_none()
                && in_parameter_list(self.root, &target.pointer);
            if !(shared || inside_data || shifted) {
                self.convert_target(target, document);
            }
        }
    }

    /// Converts one target where the 3.0 tree holds it, if it holds it at all.
    fn convert_target(&mut self, target: &Target<'_>, document: &mut Value) -> Option<()> {
        let reference = self
            .rewrite_reference(target.reference)
            .unwrap_or_else(|| target.reference.to_owned());
        let at = local_pointer(&reference)?;
        let node = document.pointer_mut(&at)?;
        // Converted under an extension, outside every construct, so it anchors its own diagnostics.
        *node = self.within(target.pointer.clone(), |converter| {
            converter.schema(target.node, &target.pointer, &at, FileFormat::Binary)
        });
        self.reverse
            .insert(at, target.pointer.clone(), Mode::Prefix);
        Some(())
    }

    /// Restores, as written, every rewritten reference whose target the conversion removed, such as a tuple's `items/0` or a replaced `format`, so the loader reports the pointer the user wrote.
    pub(super) fn revert_unresolved(&self, document: &mut Value) {
        for (at, written, rewritten) in &self.rewritten {
            let resolves = local_pointer(rewritten)
                .is_some_and(|pointer| evaluate_pointer(document, &pointer).is_ok());
            // A node written twice, as a second form field of one name is, holds the reference of the last write only.
            if !resolves
                && let Some(schema) = document.pointer_mut(at).and_then(Value::as_object_mut)
                && schema.get("$ref").and_then(Value::as_str) == Some(rewritten.as_str())
            {
                schema.insert("$ref".to_owned(), Value::String(written.clone()));
            }
        }
    }
}

/// The percent-decoded, still escaped pointer a same-document reference names, or `None` for the whole document or an anchor.
fn local_pointer(reference: &str) -> Option<String> {
    let pointer = percent_decode(reference.strip_prefix('#')?).ok()?;
    pointer.starts_with('/').then_some(pointer)
}

/// How the reference scan reads the node at a 2.0 pointer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Descent {
    /// The position the scan reads the node at, or `None` once the path passes through data.
    position: Option<Position>,
    /// Whether the path passes through a member the converter copies as data because it is an extension (`x-`).
    extension: bool,
}

/// Reads the path to the node at a 2.0 pointer the way the reference scan reads the document.
fn descend(root: &Map<String, Value>, pointer: &str) -> Descent {
    descend_from(root, pointer).unwrap_or(Descent {
        position: None,
        extension: false,
    })
}

fn descend_from(root: &Map<String, Value>, pointer: &str) -> Option<Descent> {
    enum Node<'doc> {
        Object(&'doc Map<String, Value>),
        Array(&'doc [Value]),
    }
    let mut position = Position::Document;
    let mut node = Node::Object(root);
    for token in decoded_tokens(pointer) {
        let (child, next) = match node {
            Node::Object(object) => {
                let child = object.get(token.as_ref())?;
                (child, member_position(position, &token, child))
            }
            Node::Array(elements) => (
                elements.get(token.parse::<usize>().ok()?)?,
                element_position(position),
            ),
        };
        let extension = token.starts_with("x-");
        let copied = matches!(next, Some(Position::Written(_)));
        if next.is_none() || (extension && copied) {
            return Some(Descent {
                position: next,
                extension,
            });
        }
        position = next?;
        node = match child {
            Value::Object(object) => Node::Object(object),
            Value::Array(elements) => Node::Array(elements),
            // A scalar is the last node of a pointer that resolved.
            _ => break,
        };
    }
    Some(Descent {
        position: Some(position),
        extension: false,
    })
}

/// Whether the node at `tail` below a schema is data of that schema: an example, a `default`, an `enum` or an extension.
fn is_data_within(schema: &Value, tail: &str) -> bool {
    data_within(schema, tail).unwrap_or(false)
}

fn data_within(schema: &Value, tail: &str) -> Option<bool> {
    let mut position = Position::Schema;
    let mut node = schema;
    for token in decoded_tokens(tail) {
        let (child, next) = match node {
            Value::Array(elements) => (
                elements.get(token.parse::<usize>().ok()?)?,
                element_position(position),
            ),
            _ => {
                let child = node.get(token.as_ref())?;
                (child, member_position(position, &token, child))
            }
        };
        let Some(next) = next else {
            return Some(true);
        };
        node = child;
        position = next;
    }
    Some(false)
}

/// Whether two escaped pointers name the same node or one lies inside the other.
fn overlaps(first: &str, second: &str) -> bool {
    let inside = |inner: &str, outer: &str| {
        inner
            .strip_prefix(outer)
            .is_some_and(|tail| tail.is_empty() || tail.starts_with('/'))
    };
    inside(first, second) || inside(second, first)
}

/// Whether a 2.0 pointer lies inside an element of a `parameters` list the converter rebuilds, whose elements move to other 3.0 indices.
fn in_parameter_list(root: &Map<String, Value>, pointer: &str) -> bool {
    let tokens = decoded_tokens(pointer);
    let tokens = tokens.iter().map(AsRef::as_ref).collect::<Vec<&str>>();
    let item = |template: &str| root.get("paths").and_then(|paths| paths.get(template));
    let list = match tokens.as_slice() {
        ["paths", template, "parameters", _, ..] if !template.starts_with("x-") => {
            item(template).and_then(|item| item.get("parameters"))
        }
        ["paths", template, method, "parameters", _, ..]
            if !template.starts_with("x-") && is_method(method) =>
        {
            item(template)
                .and_then(|item| item.get(*method))
                .and_then(|operation| operation.get("parameters"))
        }
        _ => None,
    };
    list.is_some_and(Value::is_array)
}

/// Whether a response, past every same-document `$ref`, has a `schema`, so the converter inlines it where it is referred to.
fn response_has_schema(root: &Map<String, Value>, response: &Value) -> bool {
    let mut node = response;
    let mut seen = BTreeSet::new();
    while let Some(Value::String(reference)) = node.get("$ref") {
        let Some((pointer, next)) = local_node(root, reference) else {
            return false;
        };
        if !seen.insert(pointer) {
            return false;
        }
        node = next;
    }
    node.get("schema").is_some()
}

/// The percent-decoded, still escaped pointer of a same-document reference that names nothing in the 2.0 document, or `None` when it names a node, or is not a JSON Pointer fragment, which the loader reports in its own terms.
pub(super) fn missing_target(root: &Map<String, Value>, reference: &str) -> Option<String> {
    let pointer = percent_decode(reference.strip_prefix('#')?).ok()?;
    validate_pointer(&pointer).ok()?;
    (!pointer.is_empty() && local_node(root, reference).is_none()).then_some(pointer)
}

/// A same-document reference's decoded pointer and the node it names in the 2.0 document.
pub(super) fn local_node<'doc>(
    root: &'doc Map<String, Value>,
    reference: &str,
) -> Option<(String, &'doc Value)> {
    let pointer = percent_decode(reference.strip_prefix('#')?).ok()?;
    let node = node_in(root, &pointer)?;
    Some((pointer, node))
}

/// The node an escaped, percent-decoded pointer names in a 2.0 document, or `None` for the whole document and for nothing.
pub(super) fn node_in<'doc>(root: &'doc Map<String, Value>, pointer: &str) -> Option<&'doc Value> {
    let tokens = pointer.strip_prefix('/')?;
    let (first, rest) = tokens
        .find('/')
        .map_or((tokens, ""), |end| (&tokens[..end], &tokens[end..]));
    evaluate_pointer(
        root.get(unescape_pointer_token_borrowed(first).ok()?.as_ref())?,
        rest,
    )
    .ok()
}

/// How the loader reads a node of the converted document, translated back onto the 2.0 node it is built from.
///
/// The positions of 2.0 objects the converter rebuilds are kept apart, so their members are read as what they become: a parameter's or header's `default` and `enum` move into a 3.0 schema, where they are data, and fields the converter drops are never walked.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum Position {
    /// A schema the converter rewrites, so a tuple `items` in it is replaced.
    Schema,
    SchemaMap,
    SchemaArray,
    /// A schema the converter copies as written, which the loader reads exactly as `child_context` does.
    CopiedSchema,
    CopiedSchemaMap,
    CopiedSchemaArray,
    /// A node the converter copies as written that is no schema, which the loader reads in this context of its own walk.
    Written(WalkContext),
    Document,
    Paths,
    PathItem,
    Operation,
    ParameterList,
    RootParameters,
    /// A Parameter Object, its keywords moved into a 3.0 schema.
    Parameter,
    /// An operation's responses, whose `x-` members are copied as written.
    Responses,
    /// The root `responses`, every member of which is converted as a response.
    RootResponses,
    Response,
    Headers,
    /// A Header Object, its keywords moved into a 3.0 schema.
    Header,
}

/// A same-document `$ref` target, with the position its reference stands in and the reference as written.
#[derive(Clone, Debug)]
pub(super) struct Target<'doc> {
    pub(super) pointer: String,
    pub(super) node: &'doc Value,
    pub(super) position: Position,
    pub(super) reference: &'doc str,
}

/// Whether a `$ref` names this document: a fragment, or the empty reference, which RFC 3986 section 4.4 resolves to the document itself.
pub(super) fn names_this_document(reference: &str) -> bool {
    reference.is_empty() || reference.starts_with('#')
}

/// Where a refused `$ref` to another document stands.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RefusalKind {
    /// A path item, whose request body, form fields and media depend on the `consumes` and `produces` of the document that holds it (OASTS2341).
    PathItem,
    /// Any other position where Swagger 2.0 defines no Reference Object (OASTS2343).
    Position,
}

/// A `$ref` to another document where Swagger 2.0 allows no reference, whose holder the converter removes before it converts anything, so the loader never follows it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Refusal<'doc> {
    pub(super) kind: RefusalKind,
    /// The escaped 2.0 pointer of the object holding the `$ref`.
    pub(super) holder: String,
    /// The reference as written.
    pub(super) reference: &'doc str,
}

/// What the reference scan found in a 2.0 document.
#[derive(Debug)]
pub(super) struct Scanned<'doc> {
    /// Every same-document target, each once per position, in the order the scan reached them.
    pub(super) targets: Vec<Target<'doc>>,
    /// Every `$ref` to another document the converter refuses, each holder once, in the order the scan reached them.
    pub(super) refusals: Vec<Refusal<'doc>>,
    /// Whether a `$ref` to another document stands where Swagger 2.0 allows one, so the document reads another document the loader follows.
    pub(super) external: bool,
}

/// Why a `$ref` to another document read at `position` is refused, or `None` where Swagger 2.0 allows one: a schema, an element of a `parameters` list or a root parameter, and a response (`2.0#reference-object`).
///
/// Anywhere else, such as `definitions` itself, `paths`, an operation, a `responses` map, a security scheme or a header, Swagger 2.0 defines no Reference Object (`2.0#definitionsObject`, `2.0#parametersDefinitionsObject`, `2.0#responsesDefinitionsObject`).
fn refusal_kind(position: Position) -> Option<RefusalKind> {
    match position {
        Position::Schema | Position::CopiedSchema | Position::Parameter | Position::Response => {
            None
        }
        Position::PathItem => Some(RefusalKind::PathItem),
        _ => Some(RefusalKind::Position),
    }
}

/// Scans the 2.0 document for every same-document target and every `$ref` to another document the converter refuses, at the positions where the loader follows the converted reference.
///
/// A string under an `x-` field, an example, a converted parameter's or header's `default` or `enum`, or a field the converter drops is data, and a tuple `items` is replaced, so none of them is a reference.
/// The loader walks a same-document target where the reference stands, so each target is scanned too, with the referring position, after the document itself, and what it holds is reported after everything found in document order.
/// A `$ref` to another document where Swagger 2.0 allows one is left as written for the loader to follow.
pub(super) fn scan_references(root: &Map<String, Value>) -> Scanned<'_> {
    let mut scan = Scan {
        root,
        targets: Vec::new(),
        refusals: Vec::new(),
        seen: BTreeSet::new(),
        external: false,
    };
    let mut pointer = String::new();
    scan.object(root, Position::Document, &mut pointer);
    let mut next = 0;
    while let Some(Target {
        pointer: target,
        node,
        position,
        ..
    }) = scan.targets.get(next).cloned()
    {
        next += 1;
        let mut pointer = target;
        scan.value(node, position, &mut pointer);
    }
    Scanned {
        targets: scan.targets,
        refusals: scan.refusals,
        external: scan.external,
    }
}

/// The 2.0 root without the object holding each refused `$ref`, which is removed from its parent; a `$ref` on the root itself is removed alone.
pub(super) fn without_refused(
    root: &Map<String, Value>,
    refusals: &[Refusal<'_>],
) -> Map<String, Value> {
    let holders = refusals
        .iter()
        .map(|refusal| refusal.holder.as_str())
        .collect::<BTreeSet<&str>>();
    let mut pointer = String::new();
    let mut pruned = pruned_object(root, &holders, &mut pointer);
    if holders.contains("") {
        pruned.shift_remove("$ref");
    }
    pruned
}

/// Rewrites every `$ref` in a copy of a node read at `position` where Swagger 2.0 allows a reference and the loader follows it, so the copy names the same nodes from the document it is placed in.
///
/// A `$ref` where Swagger 2.0 allows none is left as written, so the conversion of the copy refuses it in the words its own document's conversion does.
pub(super) fn rebase_references(
    value: &mut Value,
    position: Position,
    rebase: &dyn Fn(&str) -> String,
) {
    match value {
        Value::Object(object) => {
            let reads_references = !matches!(
                position,
                Position::SchemaMap
                    | Position::SchemaArray
                    | Position::CopiedSchemaMap
                    | Position::CopiedSchemaArray
            );
            if reads_references
                && refusal_kind(position).is_none()
                && let Some(Value::String(reference)) = object.get_mut("$ref")
            {
                *reference = rebase(reference);
            }
            for (name, child) in object.iter_mut() {
                if reads_references && matches!(name.as_str(), "$ref" | "$id") {
                    continue;
                }
                if let Some(child_position) = member_position(position, name, child) {
                    rebase_references(child, child_position, rebase);
                }
            }
        }
        Value::Array(elements) => {
            // Nothing in an array the loader reads no element of is rebased.
            let children = element_position(position)
                .map(|element| elements.iter_mut().map(move |child| (element, child)))
                .into_iter()
                .flatten();
            for (element, child) in children {
                rebase_references(child, element, rebase);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

fn pruned_object(
    object: &Map<String, Value>,
    holders: &BTreeSet<&str>,
    pointer: &mut String,
) -> Map<String, Value> {
    object
        .iter()
        .filter_map(|(name, child)| {
            let length = pointer.len();
            push_pointer_token(pointer, name);
            let kept = (!holders.contains(pointer.as_str()))
                .then(|| (name.clone(), pruned_value(child, holders, pointer)));
            pointer.truncate(length);
            kept
        })
        .collect()
}

/// A copy of `value` at `pointer` without the holders under it; a subtree that holds none is cloned as it is.
fn pruned_value(value: &Value, holders: &BTreeSet<&str>, pointer: &mut String) -> Value {
    let holds = |pointer: &str| {
        holders.iter().any(|holder| {
            holder
                .strip_prefix(pointer)
                .is_some_and(|tail| tail.starts_with('/'))
        })
    };
    match value {
        Value::Object(object) if holds(pointer) => {
            Value::Object(pruned_object(object, holders, pointer))
        }
        Value::Array(elements) if holds(pointer) => Value::Array(
            elements
                .iter()
                .enumerate()
                .filter_map(|(index, element)| {
                    let length = pointer.len();
                    push_pointer_index(pointer, index);
                    let kept = (!holders.contains(pointer.as_str()))
                        .then(|| pruned_value(element, holders, pointer));
                    pointer.truncate(length);
                    kept
                })
                .collect(),
        ),
        _ => value.clone(),
    }
}

struct Scan<'doc> {
    root: &'doc Map<String, Value>,
    /// Same-document targets to scan, each with the position its reference stands in.
    targets: Vec<Target<'doc>>,
    refusals: Vec<Refusal<'doc>>,
    /// Target pointers already queued per position, so a reference cycle ends.
    seen: BTreeSet<(String, Position)>,
    external: bool,
}

impl<'doc> Scan<'doc> {
    fn value(&mut self, value: &'doc Value, position: Position, pointer: &mut String) {
        match value {
            Value::Object(object) => self.object(object, position, pointer),
            Value::Array(elements) => {
                let Some(element) = element_position(position) else {
                    return;
                };
                for (index, child) in elements.iter().enumerate() {
                    let length = pointer.len();
                    push_pointer_index(pointer, index);
                    self.value(child, element, pointer);
                    pointer.truncate(length);
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
        }
    }

    fn object(
        &mut self,
        object: &'doc Map<String, Value>,
        position: Position,
        pointer: &mut String,
    ) {
        // A schema map never holds a reference for the loader, but a root `definitions` written as `{$ref: …}` is a split document, which this refusal names better than a schema called `$ref`.
        let reads_references = match position {
            Position::SchemaMap => pointer == "/definitions",
            Position::SchemaArray | Position::CopiedSchemaMap | Position::CopiedSchemaArray => {
                false
            }
            _ => true,
        };
        if reads_references && let Some(Value::String(reference)) = object.get("$ref") {
            if !names_this_document(reference) {
                // The holder is removed, so nothing in it is read, except the root, which loses its `$ref` alone; one reached again through a target is reported once.
                if let Some(kind) = refusal_kind(position) {
                    if !self
                        .refusals
                        .iter()
                        .any(|refusal| refusal.holder == *pointer)
                    {
                        self.refusals.push(Refusal {
                            kind,
                            holder: pointer.clone(),
                            reference,
                        });
                    }
                    if !pointer.is_empty() {
                        return;
                    }
                } else {
                    self.external = true;
                }
            } else if position != Position::SchemaMap
                && let Some((target, node)) = local_node(self.root, reference)
                && let Some(position) = target_position(self.root, position, &target, node)
                && self.seen.insert((target.clone(), position))
            {
                self.targets.push(Target {
                    pointer: target,
                    node,
                    position,
                    reference,
                });
            }
            // A Reference Object stands for its target alone: the converter drops what it holds beside `$ref`.
            if matches!(position, Position::Parameter | Position::Response) {
                return;
            }
        }
        for (name, child) in object {
            if reads_references && matches!(name.as_str(), "$ref" | "$id") {
                continue;
            }
            let Some(child_position) = member_position(position, name, child) else {
                continue;
            };
            let length = pointer.len();
            push_pointer_token(pointer, name);
            self.value(child, child_position, pointer);
            pointer.truncate(length);
        }
    }
}

/// The position a same-document target is read at, where its reference stands at `referring`: what the converter builds there, or, for a target it keeps in its 2.0 shape, what the loader walks from the context the converted referrer stands in; `None` for a reference the converter drops.
fn target_position(
    root: &Map<String, Value>,
    referring: Position,
    pointer: &str,
    node: &Value,
) -> Option<Position> {
    let at = descend(root, pointer).position;
    let position = match referring {
        Position::Schema | Position::CopiedSchema if at == Some(Position::Schema) => {
            Position::Schema
        }
        Position::Schema | Position::CopiedSchema => Position::CopiedSchema,
        // A response with a schema is inlined where it is referred to, converted.
        Position::Response if at == Some(Position::Response) || response_has_schema(root, node) => {
            Position::Response
        }
        // A parameter the converter does not write in a place of its own is converted where it is referred to.
        Position::Parameter => Position::Parameter,
        referring if at == Some(referring) => referring,
        // A path item outside `paths` is refused at its reference, which is dropped.
        Position::PathItem => return None,
        Position::Paths
        | Position::Responses
        | Position::RootResponses
        | Position::RootParameters
        | Position::Headers => NON_SCHEMA_MAP,
        Position::Document | Position::Operation | Position::Response | Position::Header => {
            NON_SCHEMA
        }
        referring => referring,
    };
    Some(position)
}

/// Whether a same-document `$ref` from a path item names a path item the converter converts where it stands, one under `paths`; a reference to nothing is `None`, kept for the loader to report.
pub(super) fn names_converted_path_item(
    root: &Map<String, Value>,
    reference: &str,
) -> Option<bool> {
    let (pointer, _) = local_node(root, reference)?;
    Some(descend(root, &pointer).position == Some(Position::PathItem))
}

/// An OpenAPI object copied as written.
const NON_SCHEMA: Position = Position::Written(WalkContext::NonSchema);
/// A map of OpenAPI objects keyed by names the document chooses, copied as written.
const NON_SCHEMA_MAP: Position = Position::Written(WalkContext::NonSchemaMap);

/// The position of a node copied as written that the loader reads in `context`, or `None` when it reads none of it.
///
/// The loader reads no member or element of an OpenAPI object as a map or list of schemas, except `components.schemas`, which the converter writes itself.
fn written(context: WalkContext) -> Option<Position> {
    match context {
        WalkContext::Schema => Some(Position::CopiedSchema),
        WalkContext::Skip => None,
        context => Some(Position::Written(context)),
    }
}

/// The position of each element of an array at `position`, or `None` when the loader reads none of them.
fn element_position(position: Position) -> Option<Position> {
    match position {
        Position::Schema | Position::SchemaArray => Some(Position::Schema),
        Position::CopiedSchema | Position::CopiedSchemaArray => Some(Position::CopiedSchema),
        Position::SchemaMap | Position::CopiedSchemaMap => None,
        Position::ParameterList => Some(Position::Parameter),
        Position::Written(context) => written(array_child_context(context)),
        _ => Some(NON_SCHEMA),
    }
}

/// The position of the member `name` of an object at `position`, or `None` for data and for a field the converter drops.
fn member_position(position: Position, name: &str, child: &Value) -> Option<Position> {
    let extension = name.starts_with("x-");
    let object = child.is_object();
    match position {
        Position::SchemaMap | Position::SchemaArray => Some(Position::Schema),
        Position::CopiedSchemaMap | Position::CopiedSchemaArray => Some(Position::CopiedSchema),
        // The one pointer `child_context` reads, `/components`, names the section the converter writes, never a node it copies as written.
        Position::Written(context) => written(child_context(context, "", name, child, false)),
        Position::Schema => match schema_member(name, child) {
            SchemaMember::Schema => Some(Position::Schema),
            SchemaMember::SchemaMap => Some(Position::SchemaMap),
            SchemaMember::SchemaArray => Some(Position::SchemaArray),
            SchemaMember::Tuple | SchemaMember::Data => None,
        },
        Position::CopiedSchema => match schema_member(name, child) {
            SchemaMember::Schema => Some(Position::CopiedSchema),
            SchemaMember::SchemaMap => Some(Position::CopiedSchemaMap),
            SchemaMember::SchemaArray | SchemaMember::Tuple => Some(Position::CopiedSchemaArray),
            SchemaMember::Data => None,
        },
        Position::Document => match name {
            "definitions" => Some(Position::SchemaMap),
            "parameters" if object => Some(Position::RootParameters),
            "responses" if object => Some(Position::RootResponses),
            "paths" if object => Some(Position::Paths),
            // Converted into `components.securitySchemes`, which the loader reads as a map.
            "securityDefinitions" if object => Some(NON_SCHEMA_MAP),
            // Replaced by what the converter writes, or read only to build it.
            "components" | "servers" | "consumes" | "produces" | "host" | "basePath"
            | "schemes" => None,
            _ => written_member(name, child, Position::CopiedSchema),
        },
        Position::Paths | Position::Responses if extension => Some(NON_SCHEMA),
        Position::Paths => Some(Position::PathItem),
        Position::Responses | Position::RootResponses => Some(Position::Response),
        // A list of parameters holds them as elements, never as members.
        Position::RootParameters | Position::ParameterList => Some(
            // A root formData parameter is kept in its 2.0 shape, which the loader walks as written.
            if child.get("in").and_then(Value::as_str) == Some("formData")
                && child.get("$ref").is_none()
            {
                NON_SCHEMA
            } else {
                Position::Parameter
            },
        ),
        Position::Headers => Some(Position::Header),
        Position::PathItem => match name {
            "parameters" if child.is_array() => Some(Position::ParameterList),
            method if is_method(method) => Some(Position::Operation),
            "trace" | "servers" => None,
            _ => written_member(name, child, Position::CopiedSchema),
        },
        Position::Operation => match name {
            "parameters" if child.is_array() => Some(Position::ParameterList),
            "responses" if object => Some(Position::Responses),
            "consumes" | "produces" | "schemes" | "requestBody" | "servers" | "callbacks" => None,
            _ => written_member(name, child, Position::CopiedSchema),
        },
        Position::Parameter | Position::Header => match name {
            // Data once moved into the 3.0 schema, or fields the converter drops: `content` from both, and `examples` from a parameter and `schema` from a header.
            "default" | "enum" | "content" => None,
            "examples" if position == Position::Parameter => None,
            "schema" if position == Position::Header => None,
            // An Items Object becomes the `items` of a 3.0 schema, and a list of them a tuple the converter replaces.
            "items" => object.then_some(Position::Schema),
            // A body parameter's schema is converted into its request body.
            _ => written_member(name, child, Position::Schema),
        },
        Position::Response => match name {
            "headers" if object => Some(Position::Headers),
            // Keyed by media, and moved into `content` as each media's example; `content` is the converter's own.
            "examples" | "content" => None,
            _ => written_member(name, child, Position::Schema),
        },
    }
}

/// A member of an object the converter copies as written, read as the loader's `child_context` reads a member of an OpenAPI object, with its `schema` at `schema`.
fn written_member(name: &str, child: &Value, schema: Position) -> Option<Position> {
    match child_context(WalkContext::NonSchema, "", name, child, false) {
        WalkContext::Schema if name == "schema" => Some(schema),
        context => written(context),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Map, Value, json};

    use super::{RefusalKind, missing_target, scan_references, without_refused};
    use crate::swagger2::Converter;
    use crate::swagger2::tests::converted;

    const POSITION: RefusalKind = RefusalKind::Position;
    const PATH_ITEM: RefusalKind = RefusalKind::PathItem;

    /// Every refused `$ref` to another document, as its kind and the pointer of the `$ref` member, in the order the scan reports them.
    fn refusals(root: &Map<String, Value>) -> Vec<(RefusalKind, String)> {
        scan_references(root)
            .refusals
            .into_iter()
            .map(|refusal| (refusal.kind, format!("{}/$ref", refusal.holder)))
            .collect()
    }

    fn refused(kind: RefusalKind, pointer: &str) -> Vec<(RefusalKind, String)> {
        vec![(kind, pointer.to_owned())]
    }

    fn root(document: Value) -> Map<String, Value> {
        document
            .as_object()
            .cloned()
            .expect("a test document is an object")
    }

    fn petstore() -> Map<String, Value> {
        root(json!({
            "swagger": "2.0",
            "parameters": { "limit": { "name": "limit", "in": "query", "type": "integer" } },
            "definitions": {
                "Pet": { "properties": { "name": { "type": "string" }, "x y": { "type": "string" }, "~k": {} } },
                "a/b~c": { "properties": { "x y": { "type": "string" } } }
            },
            "tags": [{ "name": "pets" }]
        }))
    }

    #[test]
    fn a_schema_target_copied_under_an_extension_is_converted_where_it_stands() {
        let conversion = converted(json!({
            "swagger": "2.0",
            "definitions": {
                "A": { "$ref": "#/x-shared/B" },
                "C": { "$ref": "#/definitions/D/x-inline" },
                "D": { "type": "object", "x-inline": { "type": "file" }, "example": { "x-nullable": true } },
                "F": { "$ref": "#/definitions/D/example" },
                "G": { "$ref": "#/paths/x-group/0" },
                "Title": { "$ref": "#/info/title" },
                "Tag": { "$ref": "#/tags/0" },
                "Field": { "$ref": "#/parameters/x-f/items" }
            },
            "info": { "title": "t", "version": "1" },
            "tags": [{ "name": "x-nullable" }],
            "parameters": { "x-f": { "name": "f", "in": "formData", "type": "array", "items": { "type": "file" } } },
            "x-shared": {
                "B": {
                    "x-nullable": true,
                    "properties": {
                        "d": { "$ref": "#/definitions/D" },
                        "e": { "$ref": "#/x-more/E" }
                    }
                }
            },
            "x-more": { "E": { "type": ["integer", "null"] } },
            "paths": { "x-group": [{ "items": [{}] }] }
        }));

        assert_eq!(
            serde_json::to_string(&conversion.value).expect("serializes"),
            concat!(
                r##"{"openapi":"3.0.4","components":{"schemas":{"##,
                r##""A":{"$ref":"#/x-shared/B"},"C":{"$ref":"#/components/schemas/D/x-inline"},"##,
                r##""D":{"type":"object","x-inline":{"type":"string","format":"binary"},"example":{"x-nullable":true}},"##,
                r##""F":{"$ref":"#/components/schemas/D/example"},"G":{"$ref":"#/paths/x-group/0"},"##,
                r##""Title":{"$ref":"#/info/title"},"Tag":{"$ref":"#/tags/0"},"Field":{"$ref":"#/parameters/x-f/items"}},"##,
                r##""parameters":{"x-f":{"name":"f","in":"formData","type":"array","items":{"type":"file"}}}},"##,
                r##""info":{"title":"t","version":"1"},"tags":[{"name":"x-nullable"}],"##,
                r##""x-shared":{"B":{"nullable":true,"properties":{"d":{"$ref":"#/components/schemas/D"},"e":{"$ref":"#/x-more/E"}}}},"##,
                r##""x-more":{"E":{"type":"integer","nullable":true}},"##,
                r##""paths":{"x-group":[{"items":{}}]}}"##
            )
        );
        assert_eq!(
            conversion.reverse.origin("/x-shared/B/nullable"),
            "/x-shared/B/x-nullable"
        );
        assert_eq!(
            conversion
                .reverse
                .origin("/components/schemas/D/x-inline/format"),
            "/definitions/D/x-inline/type"
        );
        assert_eq!(
            conversion.reverse.origin("/x-more/E/nullable"),
            "/x-more/E/type"
        );
        assert_eq!(
            conversion
                .diagnostics
                .iter()
                .map(|diagnostic| (diagnostic.code, diagnostic.json_pointer.as_deref()))
                .collect::<Vec<_>>(),
            [("OASTS2332", Some("/paths/x-group/0/items"))]
        );
    }

    #[test]
    fn a_target_the_parser_also_reads_another_way_is_left_as_written() {
        let conversion = converted(json!({
            "swagger": "2.0",
            "definitions": {
                "A": { "$ref": "#/x-shared/B" },
                "C": { "$ref": "#/x-shared/B/example" },
                "P": { "$ref": "#/x-p" },
                "S2": { "$ref": "#/paths/~1a/post/parameters/1/x-s" },
                "S1": { "$ref": "#/paths/~1a/post/parameters/0/x-s" },
                "S3": { "$ref": "#/paths/~1a/parameters/0/x-s" },
                "Branch": { "$ref": "#/x-shared/B/allOf/0/default" }
            },
            "x-shared": { "B": { "type": "object", "example": { "x-nullable": true }, "allOf": [{ "default": { "x-nullable": true } }] } },
            "x-p": { "get": { "responses": {} }, "x-nullable": true },
            "paths": {
                "/p": { "get": { "responses": { "200": { "$ref": "#/x-p" } } } },
                "/a": {
                    "parameters": [{ "name": "g", "in": "formData", "type": "string", "x-s": { "x-nullable": true } }],
                    "post": { "parameters": [
                    { "name": "f", "in": "formData", "type": "string", "x-s": { "x-nullable": true } },
                    { "name": "q", "in": "query", "type": "string", "x-s": { "type": ["integer", "null"] } }
                ] } }
            }
        }));

        assert_eq!(
            serde_json::to_string(&conversion.value["x-shared"]).expect("serializes"),
            r#"{"B":{"type":"object","example":{"x-nullable":true},"allOf":[{"default":{"x-nullable":true}}]}}"#
        );
        assert_eq!(
            serde_json::to_string(&conversion.value["x-p"]).expect("serializes"),
            r#"{"get":{"responses":{}},"x-nullable":true}"#
        );
        assert_eq!(
            serde_json::to_string(&conversion.value["paths"]["/a"]["post"]["parameters"])
                .expect("serializes"),
            r#"[{"name":"q","in":"query","schema":{"type":"string"},"x-s":{"type":"integer","nullable":true}}]"#
        );
        assert_eq!(
            serde_json::to_string(&conversion.value["components"]["schemas"]["S2"])
                .expect("serializes"),
            r##"{"$ref":"#/paths/~1a/post/parameters/0/x-s"}"##
        );
    }

    #[test]
    fn a_rewritten_reference_whose_target_the_conversion_removed_is_restored_as_written() {
        let conversion = converted(json!({
            "swagger": "2.0",
            "definitions": {
                "Tuple": { "type": "array", "items": [{ "type": "string" }] },
                "Nullable": { "type": "string", "x-nullable": true },
                "Listed": { "type": ["string", "integer", "boolean"] },
                "ToTuple": { "$ref": "#/definitions/Tuple/items/0" },
                "ToFlag": { "$ref": "#/definitions/Nullable/x-nullable" },
                "ToListed": { "$ref": "#/definitions/Listed/type/1" },
                "Kept": { "$ref": "#/definitions/Nullable/type" },
                "Shared": { "$ref": "#/x-shared/B" },
                "Inner": { "$ref": "#/x-shared/B/properties/t" }
            },
            "x-shared": { "B": { "properties": { "t": { "$ref": "#/definitions/Tuple/items/0" } } } }
        }));

        // Converted once as part of B and once as a target of its own, then restored once.
        assert_eq!(
            serde_json::to_string(&conversion.value["x-shared"]).expect("serializes"),
            r##"{"B":{"properties":{"t":{"$ref":"#/definitions/Tuple/items/0"}}}}"##
        );

        assert_eq!(
            serde_json::to_string(&conversion.value["components"]["schemas"]).expect("serializes"),
            concat!(
                r##"{"Tuple":{"type":"array","items":{}},"Nullable":{"type":"string","nullable":true},"Listed":{},"##,
                r##""ToTuple":{"$ref":"#/definitions/Tuple/items/0"},"##,
                r##""ToFlag":{"$ref":"#/definitions/Nullable/x-nullable"},"##,
                r##""ToListed":{"$ref":"#/definitions/Listed/type/1"},"##,
                r##""Kept":{"$ref":"#/components/schemas/Nullable/type"},"##,
                r##""Shared":{"$ref":"#/x-shared/B"},"Inner":{"$ref":"#/x-shared/B/properties/t"}}"##
            )
        );
    }

    #[test]
    fn a_definitions_reference_is_rewritten_with_its_tail_kept_as_written() {
        let root = petstore();
        let converter = Converter::new(&root, "workspace/openapi.yaml", None);

        for (reference, rewritten) in [
            ("#/definitions/Pet", "#/components/schemas/Pet"),
            (
                "#/definitions/Pet/properties/name",
                "#/components/schemas/Pet/properties/name",
            ),
            (
                "#/definitions/Pet/properties/~0k",
                "#/components/schemas/Pet/properties/~0k",
            ),
            (
                "#/definitions/Pet/properties/x%20y",
                "#/components/schemas/Pet/properties/x%20y",
            ),
            (
                "#/definitions/a~1b~0c/properties/x%20y",
                "#/components/schemas/a~1b~0c/properties/x%20y",
            ),
            ("#/definitions/P%65t", "#/components/schemas/P%65t"),
            ("#/defin%69tions/Pet", "#/components/schemas/Pet"),
        ] {
            assert_eq!(
                converter.rewrite_reference(reference).as_deref(),
                Some(rewritten),
                "{reference}"
            );
        }
    }

    #[test]
    fn a_reference_whose_target_is_missing_is_kept_as_written() {
        let root = petstore();
        let converter = Converter::new(&root, "workspace/openapi.yaml", None);

        for reference in [
            "#/definitions/Missing",
            "#/definitions/Pet/properties/missing",
            "#/definitions/Pet/properties/name/type/deeper",
            "#/definitions/%zz",
        ] {
            assert_eq!(converter.rewrite_reference(reference), None, "{reference}");
        }
    }

    #[test]
    fn a_reference_outside_every_moved_prefix_is_kept_as_written() {
        let root = petstore();
        let converter = Converter::new(&root, "workspace/openapi.yaml", None);

        for reference in [
            "#/parameters/limit",
            "#/tags/0",
            "#/definitionsX/Pet",
            "#",
            "#Pet",
            "other.yaml#/definitions/Pet",
        ] {
            assert_eq!(converter.rewrite_reference(reference), None, "{reference}");
        }
    }

    #[test]
    fn the_longest_registered_prefix_is_rewritten() {
        let root = root(json!({
            "parameters": { "body": { "in": "body", "name": "body", "schema": { "properties": { "a": {} } } } }
        }));
        let mut converter = Converter::new(&root, "workspace/openapi.yaml", None);
        converter.reference_prefixes.insert(
            "/parameters".to_owned(),
            "/components/parameters".to_owned(),
        );
        converter.reference_prefixes.insert(
            "/parameters/body/schema".to_owned(),
            "/components/requestBodies/body/content/application~1json/schema".to_owned(),
        );

        assert_eq!(
            converter
                .rewrite_reference("#/parameters/body/schema/properties/a")
                .as_deref(),
            Some("#/components/requestBodies/body/content/application~1json/schema/properties/a")
        );
        assert_eq!(
            converter
                .rewrite_reference("#/parameters/body/in")
                .as_deref(),
            Some("#/components/parameters/body/in")
        );
    }

    #[test]
    fn a_local_target_is_the_node_the_loader_would_resolve() {
        let root = petstore();
        let converter = Converter::new(&root, "workspace/openapi.yaml", None);

        assert_eq!(
            converter.local_target("#/tags/0"),
            Some(&json!({ "name": "pets" }))
        );
        assert_eq!(
            converter.local_target("#/definitions/P%65t/properties/name"),
            Some(&json!({ "type": "string" }))
        );
        assert_eq!(converter.local_target("#/swagger"), Some(&json!("2.0")));
        for reference in [
            "#/nothing",
            "#/tags/01",
            "#",
            "#Pet",
            "other.yaml#/tags/0",
            "#/~2",
        ] {
            assert_eq!(converter.local_target(reference), None, "{reference}");
        }
    }

    #[test]
    fn a_reference_to_another_document_is_refused_wherever_swagger_2_0_allows_none() {
        let cases = [
            (json!({ "$ref": "root.yaml" }), refused(POSITION, "/$ref")),
            (
                json!({ "paths": { "$ref": "paths.yaml" } }),
                refused(POSITION, "/paths/$ref"),
            ),
            (
                json!({ "definitions": { "$ref": "definitions.yaml" } }),
                refused(POSITION, "/definitions/$ref"),
            ),
            (
                json!({ "info": { "$ref": "info.yaml" } }),
                refused(POSITION, "/info/$ref"),
            ),
            (
                json!({ "tags": [{ "name": "a" }, { "$ref": "tag.yaml" }] }),
                refused(POSITION, "/tags/1/$ref"),
            ),
            (
                json!({ "paths": { "/a": { "$ref": "paths.yaml#/a" } } }),
                refused(PATH_ITEM, "/paths/~1a/$ref"),
            ),
            (
                json!({ "paths": { "/a": [{ "$ref": "paths.yaml#/a" }] } }),
                refused(POSITION, "/paths/~1a/0/$ref"),
            ),
            (
                json!({ "paths": { "x-shared": { "$ref": "paths.yaml#/a" } } }),
                refused(POSITION, "/paths/x-shared/$ref"),
            ),
            (
                json!({ "paths": { "/a": { "get": { "responses": { "default": { "$ref": "r.yaml#/err" } } } } } }),
                Vec::new(),
            ),
            (
                json!({ "paths": { "/a": { "get": { "responses": { "200": { "description": "d", "schema": { "not": { "$ref": "s.yaml" } } } } } } } }),
                Vec::new(),
            ),
            (
                json!({ "paths": { "/a": { "get": { "responses": { "200": { "description": "d", "headers": { "X-Rate": { "type": "array", "items": { "$ref": "h.yaml" } } } } } } } } }),
                Vec::new(),
            ),
            (
                json!({ "parameters": { "body": { "in": "body", "name": "b", "schema": { "$ref": "b.yaml" } } } }),
                Vec::new(),
            ),
            (
                json!({ "securityDefinitions": { "example": { "$ref": "auth.yaml" } } }),
                refused(POSITION, "/securityDefinitions/example/$ref"),
            ),
            (
                json!({ "definitions": { "x-a": { "$ref": "s.yaml" } } }),
                Vec::new(),
            ),
            (
                json!({ "definitions": { "A": { "patternProperties": { "^a": { "$ref": "s.yaml" } } } } }),
                Vec::new(),
            ),
            (
                json!({ "definitions": { "A": { "allOf": [{}, { "$ref": "s.yaml" }] } } }),
                Vec::new(),
            ),
            (
                json!({ "definitions": { "A": { "allOf": { "b": { "$ref": "s.yaml" } } } } }),
                Vec::new(),
            ),
            (
                json!({ "definitions": { "A": { "not": [{ "$ref": "s.yaml" }] } } }),
                Vec::new(),
            ),
            (
                json!({ "definitions": { "A": { "$ref": "#/definitions/B", "properties": { "b": { "$ref": "s.yaml" } } } } }),
                Vec::new(),
            ),
            (
                json!({ "paths": { "x-group": { "get": { "callbacks": { "onEvent": { "x-hidden": { "$ref": "other.yaml" } } } } } } }),
                refused(
                    POSITION,
                    "/paths/x-group/get/callbacks/onEvent/x-hidden/$ref",
                ),
            ),
            (
                json!({ "info": { "examples": { "e": { "x-a": 1, "value": {}, "summary": { "$ref": "e.yaml" } } } } }),
                refused(POSITION, "/info/examples/e/summary/$ref"),
            ),
        ];

        for (document, expected) in cases {
            let root = root(document);
            assert_eq!(refusals(&root), expected, "{root:?}");
        }
    }

    #[test]
    fn default_and_enum_are_references_wherever_the_converter_copies_them_as_written() {
        let reference = json!({ "$ref": "other.yaml#/A" });
        let cases = [
            (
                json!({ "info": { "default": reference.clone() } }),
                "/info/default/$ref",
            ),
            (
                json!({ "info": { "enum": [reference.clone()] } }),
                "/info/enum/0/$ref",
            ),
            (
                json!({ "parameters": { "f": { "name": "f", "in": "formData", "type": "string", "default": reference.clone() } } }),
                "/parameters/f/default/$ref",
            ),
            (
                json!({ "parameters": { "f": { "name": "f", "in": "formData", "type": "array", "items": { "type": "string", "enum": [reference.clone()] } } } }),
                "/parameters/f/items/enum/0/$ref",
            ),
            (
                json!({ "paths": { "/a": { "get": { "default": reference.clone() } } } }),
                "/paths/~1a/get/default/$ref",
            ),
            (
                json!({ "paths": { "/a": { "get": { "responses": { "200": { "description": "d", "default": reference.clone() } } } } } }),
                "/paths/~1a/get/responses/200/default/$ref",
            ),
            (
                json!({ "info": { "examples": { "a": reference.clone() } } }),
                "/info/examples/a/$ref",
            ),
            (
                json!({ "info": { "parameters": [{ "default": reference.clone() }] } }),
                "/info/parameters/0/default/$ref",
            ),
        ];

        for (document, pointer) in cases {
            let root = root(document);
            assert_eq!(refusals(&root), refused(POSITION, pointer), "{pointer}");
        }
    }

    #[test]
    fn default_and_enum_moved_into_a_schema_and_fields_the_converter_drops_are_data() {
        let reference = json!({ "$ref": "other.yaml#/A" });
        let cases = [
            json!({ "parameters": { "q": { "name": "q", "in": "query", "type": "string", "default": reference.clone(), "enum": [reference.clone()] } } }),
            json!({ "parameters": { "f": { "$ref": "#/x-f" } }, "x-f": { "name": "f", "in": "formData", "type": "string", "default": reference.clone() } }),
            json!({ "paths": { "/a": {
                "parameters": [{ "name": "f", "in": "formData", "type": "string", "default": reference.clone() }],
                "get": {
                    "parameters": [{ "$ref": "#/x-shared/h" }],
                    "responses": { "200": { "description": "d", "headers": { "X-A": { "type": "string", "default": reference.clone(), "enum": [reference.clone()] } } } }
                }
            } }, "x-shared": { "h": { "name": "h", "in": "header", "type": "string", "default": reference.clone() } } }),
            json!({ "paths": { "/a": {
                "trace": reference.clone(),
                "servers": [reference.clone()],
                "get": { "requestBody": reference.clone(), "callbacks": { "c": reference.clone() }, "servers": [reference.clone()] }
            } } }),
            json!({ "components": { "schemas": { "A": reference.clone() } }, "servers": [reference.clone()] }),
            json!({ "responses": { "x-r": { "description": "d", "headers": { "X": { "type": "string", "default": reference.clone() } } } } }),
            json!({ "definitions": { "A": { "$ref": "" } }, "paths": { "/a": { "$ref": "" } } }),
            json!({ "paths": { "/a": { "get": {
                "parameters": [{ "name": "q", "in": "query", "type": "string", "examples": { "a": reference.clone() }, "content": { "text/plain": reference.clone() } }],
                "responses": { "200": {
                    "description": "d",
                    "content": { "application/json": reference.clone() },
                    "headers": { "X": { "type": "string", "schema": reference.clone(), "content": { "text/plain": reference.clone() } } }
                } }
            } } } }),
        ];

        for document in cases {
            let root = root(document);
            assert_eq!(refusals(&root), [], "{root:?}");
        }
    }

    #[test]
    fn a_target_kept_in_its_2_0_shape_is_scanned_as_the_loader_walks_it_and_a_copied_schema_keeps_its_references()
     {
        let reference = json!({ "$ref": "other.yaml#/A" });
        let cases = [
            (
                json!({ "paths": { "x-group": { "schema": { "items": [reference.clone()] } } } }),
                Vec::new(),
            ),
            (
                json!({ "paths": { "/a": { "get": { "responses": { "x-r": { "schema": { "items": [reference.clone()] } } } } } } }),
                Vec::new(),
            ),
            (
                json!({ "definitions": { "A": { "$ref": "#/definitions/D/example" }, "D": { "example": { "items": [reference.clone()] } } } }),
                Vec::new(),
            ),
            (
                json!({
                    "paths": { "/a": { "get": { "responses": { "200": { "$ref": "#/x-r/ok" } } } } },
                    "x-r": { "ok": { "description": "d", "examples": { "application/json": reference.clone() } } }
                }),
                refused(POSITION, "/x-r/ok/examples/application~1json/$ref"),
            ),
            (
                json!({
                    "paths": { "/a": { "get": { "responses": { "200": { "$ref": "#/x-r/ok" } } } } },
                    "x-r": { "ok": { "description": "d", "headers": { "X": { "type": "string", "default": reference.clone() } } } }
                }),
                refused(POSITION, "/x-r/ok/headers/X/default/$ref"),
            ),
            (
                json!({
                    "paths": { "$ref": "#/x-paths" },
                    "x-paths": { "/a": { "get": { "callbacks": { "c": reference.clone() } } } }
                }),
                refused(POSITION, "/x-paths/~1a/get/callbacks/c/$ref"),
            ),
            (
                json!({
                    "paths": { "/a": { "get": { "responses": { "200": { "description": "d", "headers": { "X": { "$ref": "#/x-h" } } } } } } },
                    "x-h": { "type": "string", "default": reference.clone() }
                }),
                refused(POSITION, "/x-h/default/$ref"),
            ),
            (
                json!({
                    "paths": { "/a": { "get": { "responses": { "$ref": "#/x-responses" } } } },
                    "x-responses": { "200": { "description": "d", "examples": { "application/json": reference.clone() } } }
                }),
                refused(POSITION, "/x-responses/200/examples/application~1json/$ref"),
            ),
        ];

        for (document, expected) in cases {
            let root = root(document);
            assert_eq!(refusals(&root), expected, "{root:?}");
        }
    }

    #[test]
    fn a_target_the_converter_rebuilds_or_inlines_is_scanned_as_what_it_becomes() {
        let reference = json!({ "$ref": "other.yaml#/A" });
        let cases = [
            json!({
                "paths": { "/a": { "get": { "responses": { "200": { "$ref": "#/x-r/ok" } } } } },
                "x-r": { "ok": { "description": "d", "schema": {}, "examples": { "application/json": reference.clone() } } }
            }),
            json!({
                "paths": {
                    "/a": { "$ref": "#/paths/~1b" },
                    "/b": { "get": { "responses": { "200": { "description": "d", "examples": { "application/json": reference.clone() } } } } }
                }
            }),
            json!({
                "paths": { "/a": { "get": { "responses": {
                    "200": { "$ref": "#/responses/E" },
                    "201": { "$ref": "#/x-dangling" },
                    "202": { "$ref": "#/x-loop" }
                } } } },
                "responses": { "E": { "description": "d", "headers": { "X": { "type": "string", "enum": [reference.clone()] } } } },
                "x-dangling": { "$ref": "#/missing" },
                "x-loop": { "$ref": "#/x-loop" }
            }),
            json!({
                "parameters": { "p": { "name": "p", "in": "query", "type": "string" } },
                "paths": { "/a": { "get": {
                    "parameters": [{ "$ref": "#/parameters/p", "beside": reference.clone() }],
                    "responses": { "200": { "$ref": "#/responses/E", "beside": reference.clone() } }
                } } },
                "responses": { "E": { "description": "d" } }
            }),
        ];

        for document in cases {
            let root = root(document);
            assert_eq!(refusals(&root), [], "{root:?}");
        }
    }

    #[test]
    fn a_path_item_outside_paths_is_not_scanned_since_its_reference_is_dropped() {
        let reference = json!({ "$ref": "other.yaml#/A" });
        let cases = [
            json!({
                "paths": { "/a": { "$ref": "#/x-paths/a" } },
                "x-paths": { "a": { "get": { "responses": { "200": { "description": "d", "examples": { "application/json": reference.clone() } } } } } }
            }),
            json!({
                "paths": { "/a": { "$ref": "#/info/x-item" } },
                "info": { "x-item": { "get": { "parameters": [reference.clone()] } } }
            }),
        ];

        for document in cases {
            let root = root(document);
            assert_eq!(refusals(&root), [], "{root:?}");
        }
    }

    #[test]
    fn every_refused_reference_is_reported_in_document_order_and_a_kept_one_is_not() {
        let root = root(json!({
            "definitions": { "A": { "properties": { "z": { "$ref": "kept.yaml" } } } },
            "info": { "$ref": "info.yaml" },
            "tags": [{ "name": "a" }, { "$ref": "tag.yaml" }],
            "paths": { "/a": { "$ref": "item.yaml" } }
        }));

        assert_eq!(
            refusals(&root),
            [
                (POSITION, "/info/$ref".to_owned()),
                (POSITION, "/tags/1/$ref".to_owned()),
                (PATH_ITEM, "/paths/~1a/$ref".to_owned()),
            ]
        );
    }

    #[test]
    fn a_same_document_target_is_scanned_where_its_reference_stands() {
        let cases = [
            (
                json!({
                    "paths": { "/a": { "get": { "responses": { "200": { "$ref": "#/x-r/ok" } } } } },
                    "x-r": { "ok": { "description": "d", "headers": { "X": { "$ref": "other.yaml#/X" } } } }
                }),
                "/x-r/ok/headers/X/$ref",
            ),
            (
                json!({
                    "paths": { "/a": { "get": { "responses": { "200": { "$ref": "#/x-s%20b/c~1d" } } } } },
                    "x-s b": { "c/d": { "description": "d", "headers": { "X": { "$ref": "encoded.yaml" } } } }
                }),
                "/x-s b/c~1d/headers/X/$ref",
            ),
        ];

        for (document, pointer) in cases {
            let root = root(document);
            assert_eq!(refusals(&root), refused(POSITION, pointer), "{pointer}");
        }
    }

    #[test]
    fn a_reference_found_in_document_order_comes_before_one_found_through_a_target_and_each_holder_once()
     {
        let root = root(json!({
            "x-first": { "description": "d", "headers": { "H": { "$ref": "through-a-target.yaml" } } },
            "paths": {
                "/a": { "get": { "responses": { "200": { "$ref": "#/x-first" } } } },
                "/b": { "$ref": "#/paths/~1c" },
                "/c": { "get": { "responses": { "$ref": "responses.yaml" } } }
            },
            "info": { "$ref": "in-document-order.yaml" }
        }));

        assert_eq!(
            refusals(&root),
            [
                (POSITION, "/paths/~1c/get/responses/$ref".to_owned()),
                (POSITION, "/info/$ref".to_owned()),
                (POSITION, "/x-first/headers/H/$ref".to_owned()),
            ]
        );
    }

    #[test]
    fn the_object_holding_each_refused_reference_is_removed_from_its_parent() {
        let root = root(json!({
            "$ref": "root.yaml",
            "swagger": "2.0",
            "tags": [{ "$ref": "tag.yaml" }, { "name": "kept" }, { "$ref": "tag.yaml" }],
            "paths": {
                "/a": { "$ref": "item.yaml", "get": {} },
                "/b": { "get": { "responses": { "200": { "description": "d", "headers": { "X": { "$ref": "h.yaml" }, "Y": { "type": "string" } } } } } }
            },
            "definitions": { "A": { "$ref": "kept.yaml" } },
            "securityDefinitions": { "$ref": "security.yaml" }
        }));
        let scanned = scan_references(&root);

        assert_eq!(
            serde_json::to_string(&without_refused(&root, &scanned.refusals)).expect("serializes"),
            concat!(
                r#"{"swagger":"2.0","tags":[{"name":"kept"}],"#,
                r#""paths":{"/b":{"get":{"responses":{"200":{"description":"d","headers":{"Y":{"type":"string"}}}}}}},"#,
                r#""definitions":{"A":{"$ref":"kept.yaml"}}}"#
            )
        );
    }

    #[test]
    fn strings_where_the_loader_reads_no_reference_are_data() {
        let reference = json!({ "$ref": "other.yaml#/definitions/A" });
        let cases = [
            json!({ "x-shared": reference.clone() }),
            json!({ "info": { "x-logo": reference.clone() } }),
            json!({ "info": { "definitions": { "x-a": reference.clone() } } }),
            json!({ "paths": { "/a": { "get": {
                "parameters": [{ "in": "query", "name": "q", "type": "array", "default": reference.clone(), "enum": [reference.clone()], "items": [reference.clone()] }],
                "responses": { "200": { "description": "d", "examples": { "application/json": reference.clone() }, "x-ref": reference.clone() } }
            } } } }),
            json!({ "definitions": { "A": {
                "items": [reference.clone()],
                "example": reference.clone(),
                "default": reference.clone(),
                "enum": [reference.clone()],
                "xml": reference.clone(),
                "x-data": reference.clone(),
                "properties": [reference.clone()]
            } } }),
            json!({ "definitions": { "A": { "value": reference.clone(), "$id": "other.yaml", "$ref": 5 } } }),
            json!({ "definitions": { "A": { "definitions": { "$ref": "nested.yaml" } } } }),
            json!({ "definitions": { "A": { "$ref": "#/definitions/B" }, "B": { "$ref": "#/definitions/A" } } }),
            json!({ "definitions": { "A": { "$ref": "#/x-data" } }, "x-data": { "example": reference.clone() } }),
            json!({ "definitions": { "A": { "$ref": "#/missing" }, "B": { "allOf": [{ "$ref": "#/definitions/A" }] } } }),
            json!({ "info": { "links": { "l": { "parameters": { "p": reference.clone() }, "requestBody": reference.clone() } } } }),
            json!({ "info": { "examples": { "e": { "dataValue": reference.clone() } } } }),
            json!({ "paths": { "/a": { "get": { "responses": { "200": { "description": "d", "schema": { "$ref": "#/definitions/A" } } } } } } }),
        ];

        for document in cases {
            let root = root(document);
            assert_eq!(refusals(&root), [], "{root:?}");
        }
    }

    #[test]
    fn a_target_is_missing_only_when_a_well_formed_pointer_into_this_document_names_nothing() {
        let root = root(json!({
            "swagger": "2.0",
            "definitions": { "A": { "items": { "type": "string" } }, "L": { "enum": [1, 2] }, "a b": {} }
        }));
        let cases = [
            ("#/definitions/A/items", None),
            ("#/definitions/a%20b", None),
            ("#", None),
            ("", None),
            ("#anchor", None),
            ("#/definitions/~2", None),
            ("#/definitions/%zz", None),
            ("other.yaml#/definitions/Missing", None),
            ("#/definitions/Missing", Some("/definitions/Missing")),
            ("#/definitions/a%20b/x", Some("/definitions/a b/x")),
            ("#/definitions/L/enum/01", Some("/definitions/L/enum/01")),
            ("#/definitions/L/enum/2", Some("/definitions/L/enum/2")),
            ("#/components/schemas/A", Some("/components/schemas/A")),
        ];

        assert_eq!(
            cases.map(|(reference, _)| missing_target(&root, reference)),
            cases.map(|(_, missing)| missing.map(str::to_owned))
        );
    }
}
