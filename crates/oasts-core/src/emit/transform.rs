//! Date/time transform artifact emission.
//!
//! Emits, under the output root when the client artifact is enabled and any `types.dateTime` /
//! `types.date` representation is non-`string`:
//!   - `client/transform/runtime.ts` (embedded asset, verbatim);
//!   - `client/transform/result.ts` (a generated re-export of the shared result module);
//!   - component and operation codec modules for every payload reaching a transform.
//!
//! Nothing goes under the shared `runtime/` directory. Two specs may share one emitted runtime
//! whenever their `emit.importExtension` agrees, and the date options are explicitly allowed to
//! differ between them — so a runtime file whose bytes depended on a date option would break that
//! sharing. `validators/runtime.ts` is the precedent for a per-artifact runtime file, and this
//! module mirrors it.
//!
//! The re-export exists so the asset stays verbatim. Every embedded runtime asset imports only its
//! own siblings, which is what lets the emitter copy it and rewrite nothing but the import
//! extension; the codec kernel needs `TransformError` from the shared result module, which sits two
//! directories away under a configurable name. Rewriting that specifier inside the asset would make
//! the emitted codec bytes differ from the tested source bytes, so the config-dependent path lives
//! in a generated sibling instead — where config-dependent bytes belong. Re-exporting also keeps one
//! `TransformError` class per program, so the wrapper's `instanceof` still holds.

use std::collections::{BTreeMap, BTreeSet};

use foldhash::{HashMap, HashSet, HashSetExt};
use serde_json::Value;

use crate::client_model::{
    BodyPlan, ClientModel, FormFieldPlan, MultipartResponsePayload, MultipartResponsePlan,
    MultipartResponseShape, OperationPlan, PayloadDisposition, PayloadKind, QuerystringEncoding,
    QuerystringPlan, ResponseMediaPlan, ScalarPartKind,
};
use crate::diag::Diagnostic;
use crate::ir::{
    AdditionalProperties, Discriminator, Operation, PatternProperty, PatternPropertyKey,
    PrimitiveType, PropMeta, SchemaMeta, SchemaNode, SchemaRef, SourceRef, TupleRest,
};
use crate::response_media::SequenceKind;
use crate::transform::{JsonKinds, KindBranch, TransformFacts, TransformKind, UnionDispatch};

use super::client::{FormFieldRenderSchema, ResponseConversion, form_field_render_schema};
use super::model::{EmissionModel, Registrar, TextEventInt64};
use super::paths::{TRANSFORM_SUBDIR, relative_import};
use super::runtime_assets::rewrite_relative_ts_imports;
use super::{
    CODE_TRANSFORM_UNION, CODE_UNCONVERTIBLE_TRANSFORM, Emitter, GeneratedFile, ParameterGroup,
    SchemaChildMode, TypeAxis, TypePosition, import_extension, property_in_position,
    render_literal_key, render_property_key, render_ts_string, render_ts_value, source_diagnostic,
    tag_key, uppercase_first,
};

/// Emitted as `client/transform/runtime.ts`; the generated-transform call ABI is fixed to it.
const TRANSFORM_RUNTIME_TS: &str = include_str!("../../runtime/transform-runtime.ts");

/// How one union node selects the conversion to apply, once the declared discriminator has had its
/// turn. `crate::transform` settles every tier that needs only the schema shape; the discriminator
/// tier needs the emitter's allocation to resolve `mapping` values to components, so it is decided
/// here.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ResolvedDispatch {
    Identity,
    Shared,
    Kind(Vec<KindBranch>),
    /// Dispatch on a declared discriminator property. `tags[i]` are the literals selecting branch
    /// `i`; a branch proving several literals selects on any of them.
    Discriminator {
        property: String,
        tags: Vec<Vec<Value>>,
        /// The OpenAPI 3.2 `defaultMapping` branch, which converts a value no tag selects.
        default: Option<usize>,
    },
}

/// Resolves how a union node converts, or the diagnostic refusing it.
///
/// `None` means the node is not a union. Otherwise the classification comes from
/// `crate::transform`, except that an indistinguishable one gets one more chance: a declared
/// discriminator that proves a distinct literal per branch dispatches on that property. The proof
/// comes from the emitter's own discriminator machinery, which is the sole producer of those
/// semantics — a mapping value that resolves to nothing leaves the union indistinguishable rather
/// than being trusted.
pub(crate) fn resolve_dispatch(
    emitter: &Emitter<'_, '_>,
    facts: &TransformFacts<'_>,
    node: &SchemaNode,
) -> Option<Result<ResolvedDispatch, Diagnostic>> {
    let (branches, discriminator) = union_parts(node)?;
    let (left, right) = match facts.branch_dispatch(branches) {
        UnionDispatch::Identity => return Some(Ok(ResolvedDispatch::Identity)),
        UnionDispatch::Shared => return Some(Ok(ResolvedDispatch::Shared)),
        UnionDispatch::Kind(kinds) => return Some(Ok(ResolvedDispatch::Kind(kinds))),
        UnionDispatch::Indistinguishable { left, right } => (left, right),
    };
    let mut open_default = None;
    if let Some(discriminator) = discriminator {
        let (mapping_targets, _dangling) = emitter.mapping_targets(discriminator);
        // The OpenAPI 3.2 `defaultMapping` branch converts whatever no tag selects, and it need not require the tag. It must still fix the tag to literals: the dispatch narrows each tagged arm by equality, and a default branch whose tag admits any string stays in every arm's narrowed type, so the tagged conversions would not typecheck.
        let candidate = emitter.default_branch(branches, discriminator);
        let default = candidate.filter(|&index| {
            emitter
                .merged_object_property_finite(
                    &branches[index],
                    &discriminator.property_name,
                    &mut HashSet::new(),
                )
                .values
                .is_some_and(|values| !values.is_empty())
        });
        // The default branch is named as the cause only when it is the one branch that keeps the dispatch from narrowing.
        open_default = candidate.filter(|&index| {
            default.is_none()
                && emitter.discriminator_branches_fix_a_literal(
                    branches,
                    &discriminator.property_name,
                    Some(index),
                )
        });
        // The dangling-mapping warning belongs to the validation pass, which reports it once; here a
        // value that resolves to nothing simply contributes no tag.
        if let Ok(tags) =
            emitter.prove_discriminator_tags(branches, discriminator, &mapping_targets)
            && emitter.discriminator_branches_fix_a_literal(
                branches,
                &discriminator.property_name,
                default,
            )
        {
            let tags = branches
                .iter()
                .zip(tags)
                .map(|(branch, tags)| {
                    let fixed = emitter
                        .merged_object_property_finite(
                            branch,
                            &discriminator.property_name,
                            &mut HashSet::new(),
                        )
                        .values
                        .unwrap_or_default();
                    tags.into_iter()
                        .map(|tag| {
                            fixed
                                .iter()
                                .find(|value| tag_key(value) == tag)
                                .cloned()
                                .unwrap_or(Value::String(tag))
                        })
                        .collect()
                })
                .collect();
            return Some(Ok(ResolvedDispatch::Discriminator {
                property: discriminator.property_name.clone(),
                tags,
                default,
            }));
        }
    }
    let message = if let Some(index) = open_default {
        let refused = RefusedTransforms::of(emitter.model, branches);
        format!(
            "the discriminator's defaultMapping branch {index} does not fix its tag property to a literal, so a tag test cannot narrow the other branches of this union away from it and their conversions cannot be dispatched; give the default branch's tag a const or enum of its own, or {}",
            refused.advice()
        )
    } else {
        let refused = RefusedTransforms::of(emitter.model, [&branches[left], &branches[right]]);
        let (values, advice) = (refused.values(), refused.advice());
        if facts.branches_differ_only_in_optionality(branches) {
            format!(
                "branches {left} and {right} of this union convert the same {values} values but disagree on which of those properties they require, so which conversion is emitted would depend on the order the branches are declared in; make the branches agree on their required properties, or {advice}"
            )
        } else {
            format!(
                "branches {left} and {right} of this union convert {values} values differently, and no JSON value kind or discriminator tells them apart; declare a discriminator whose mapping resolves both branches and whose property each branch requires and fixes to a literal, or {advice}"
            )
        }
    };
    Some(Err(source_diagnostic(
        CODE_TRANSFORM_UNION,
        message,
        &node.meta().source,
    )))
}

/// A union's branches and its declared discriminator, or `None` when the node is not a union.
fn union_parts(node: &SchemaNode) -> Option<(&[SchemaNode], Option<&Discriminator>)> {
    match node {
        SchemaNode::OneOf {
            branches,
            discriminator,
            ..
        }
        | SchemaNode::AnyOf {
            branches,
            discriminator,
            ..
        } => Some((branches, discriminator.as_deref())),
        _ => None,
    }
}

/// Every union in the transform surface that no tier can dispatch, as the diagnostics refusing it.
///
/// The surface is bodies and request parameters — the positions the generated client actually
/// converts. Response headers, webhook payloads, and callback payloads keep wire types, so a union
/// there never converts and is never refused.
fn collect_union_refusals(
    emitter: &Emitter<'_, '_>,
    facts: &TransformFacts<'_>,
    node: &SchemaNode,
    out: &mut Vec<Diagnostic>,
) {
    // A subtree that reaches no conversion cannot hold a union that converts, so this is a
    // fast-reject over the overwhelmingly common case rather than a shortcut.
    if !facts.reaches(node) {
        return;
    }
    if let Some(Err(diagnostic)) = resolve_dispatch(emitter, facts, node) {
        out.push(diagnostic);
    }
    collect_index_signature_refusals(emitter, facts, node, out);
    collect_merged_index_signature_refusals(emitter, facts, node, out);
    collect_whole_value_base_refusals(emitter, facts, node, out);
    // The types emitter's own child walk, so this never becomes a second answer to "what is nested
    // inside this schema". `Validation` mode visits every child regardless of read/writeOnly
    // position, which is what a refusal must consider: the union is refused wherever it appears.
    emitter.for_each_schema_child(node, SchemaChildMode::Validation, &mut |child| {
        collect_union_refusals(emitter, facts, child, out);
    });
}

/// One index signature the emitted object type carries — from `additionalProperties`, or from a
/// pattern property the types emitter could express as a template-literal key.
struct IndexSignature<'schema> {
    /// The keys it types. `None` is `additionalProperties`, whose emitted `[key: string]` types
    /// every key regardless of which ones JSON Schema hands it.
    key: Option<&'schema PatternPropertyKey>,
    /// How the message names it.
    label: String,
    schema: &'schema SchemaNode,
    /// The type it gives the keys it covers, rendered only once some signature here converts.
    rendered: String,
    converts: bool,
}

/// Refuses the objects whose index signatures promise something one pass over their keys cannot
/// deliver.
///
/// A converting index signature *is* convertible beside declared properties and beside other index
/// signatures: the entries pass skips the declared keys and tests the rest. What it cannot do is
/// make disagreeing types agree. The emitted declaration is an intersection of the object literal
/// and every index signature, so a value has to satisfy all of them at once — and wherever two of
/// them can type the same key differently, no conversion produces a value that does. Those
/// documents declare a type nothing inhabits; refusing here keeps the emitted codec from being
/// where TypeScript says so.
///
/// Two converting patterns that can match one key are refused for the other reason: JSON Schema
/// applies both, one pass can apply only one, and picking silently is the failure this exists to
/// prevent.
fn collect_index_signature_refusals(
    emitter: &Emitter<'_, '_>,
    facts: &TransformFacts<'_>,
    node: &SchemaNode,
    out: &mut Vec<Diagnostic>,
) {
    let SchemaNode::Object {
        properties,
        additional_properties,
        meta,
        ..
    } = node
    else {
        return;
    };
    let mut signatures = index_signatures(facts, additional_properties, meta);
    if !signatures.iter().any(|signature| signature.converts) {
        return;
    }
    render_signatures(emitter, &mut signatures);
    for (index, signature) in signatures.iter().enumerate() {
        for other in &signatures[index + 1..] {
            if !keys_overlap(signature.key, other.key) || (!signature.converts && !other.converts) {
                continue;
            }
            // Within one object these are one pass: JSON Schema applies every matching pattern and
            // the emitted chain of key tests can select only one of them, so two that convert are
            // refused whether or not they agree. Across branches they are two passes, which is why
            // `refuse_merged_signature_pair` asks the narrower question.
            if signature.converts && other.converts {
                let refused =
                    RefusedTransforms::of(emitter.model, [signature.schema, other.schema]);
                out.push(source_diagnostic(
                    CODE_UNCONVERTIBLE_TRANSFORM,
                    format!(
                        "{} and {} both apply {} to keys they can both match, and one pass over those keys can apply only one; make their patterns disjoint, or {}",
                        signature.label,
                        other.label,
                        refused.transform(),
                        refused.advice()
                    ),
                    &meta.source,
                ));
            } else if signature.rendered != other.rendered {
                let refused =
                    RefusedTransforms::of(emitter.model, [signature.schema, other.schema]);
                out.push(source_diagnostic(
                    CODE_UNCONVERTIBLE_TRANSFORM,
                    format!(
                        "{} types the keys it shares with {} as '{}' while that one types them as '{}', and {} is bound to one of them; give them the same type, or {}",
                        signature.label,
                        other.label,
                        signature.rendered,
                        other.rendered,
                        refused.transform(),
                        refused.advice()
                    ),
                    &meta.source,
                ));
            }
        }
    }
    refuse_property_conflicts(emitter, &signatures, properties, &meta.source, out);
}

/// The index signatures one object's emitted type carries, unrendered.
///
/// Collected before anything is rendered: rendering a type is a full recursive walk, and an object
/// whose index signatures all keep their wire form has nothing to refuse and so nothing worth
/// rendering.
fn index_signatures<'schema>(
    facts: &TransformFacts<'_>,
    additional_properties: &'schema AdditionalProperties,
    meta: &'schema SchemaMeta,
) -> Vec<IndexSignature<'schema>> {
    let mut signatures = Vec::new();
    for pattern in &meta.validation_applicators().pattern_properties {
        let converts = facts.reaches(&pattern.schema);
        // A pattern the types emitter could not turn into a key type is one no emitted test can
        // select either, so it is entered with the key space of `additionalProperties` — every key.
        // It earns a place here only when it does *not* convert: something else's conversion would
        // then reach the keys this pattern governs, and the check below is what catches that. One
        // that converts selects nothing and is left as it was.
        if pattern.type_key.is_some() || !converts {
            signatures.push(IndexSignature {
                key: pattern.type_key.as_ref(),
                label: format!("pattern property '{}'", pattern.pattern),
                schema: &pattern.schema,
                rendered: String::new(),
                converts,
            });
        }
    }
    // `Schema` alone, not `Allowed(Some(_))`: the parser only ever pairs a schema with the latter
    // synthetically, never from a document — `parse::tests` says so where it covers that arm by
    // building the node directly.
    if let AdditionalProperties::Schema(additional) = additional_properties {
        signatures.push(IndexSignature {
            key: None,
            label: "the index signature".to_owned(),
            schema: additional,
            rendered: String::new(),
            converts: facts.reaches(additional),
        });
    }
    signatures
}

/// Fills in the type each signature gives the keys it covers.
fn render_signatures(emitter: &Emitter<'_, '_>, signatures: &mut [IndexSignature<'_>]) {
    for signature in signatures {
        signature.rendered = render_application_type(emitter, signature.schema);
    }
}

fn render_application_type(emitter: &Emitter<'_, '_>, schema: &SchemaNode) -> String {
    emitter.render_type(schema, TypePosition::Neutral, TypeAxis::Application, 0)
}

/// Refuses every declared property a converting signature types differently.
///
/// Every declared property, not only the ones the position keeps. This walk has no position — it
/// visits each schema once, wherever it appears — and erring the other way would let a property that
/// *is* declared in some position through, which emits a codec whose object literal TypeScript
/// rejects. A `readOnly` property refused for the request surface it is absent from is the cost of
/// that.
fn refuse_property_conflicts(
    emitter: &Emitter<'_, '_>,
    signatures: &[IndexSignature<'_>],
    properties: &[(String, SchemaNode, PropMeta)],
    source: &SourceRef,
    out: &mut Vec<Diagnostic>,
) {
    for signature in signatures.iter().filter(|signature| signature.converts) {
        for (name, schema, _) in properties {
            let rendered = render_application_type(emitter, schema);
            if key_matches(signature.key, name) && rendered != signature.rendered {
                let refused = RefusedTransforms::of(emitter.model, [signature.schema]);
                out.push(source_diagnostic(
                    CODE_UNCONVERTIBLE_TRANSFORM,
                    format!(
                        "property '{name}' is typed '{rendered}' while {} applies {} typing that same key '{}'; give it that type, drop it from the pattern's keys, or {}",
                        signature.label,
                        refused.transform(),
                        signature.rendered,
                        refused.advice()
                    ),
                    source,
                ));
            }
        }
    }
}

/// The checks `collect_index_signature_refusals` runs within one object, run again across the
/// branches of one `allOf`.
///
/// An intersection types a key by every member that covers it, so a property one branch declares
/// `string` sits under another branch's `[key: string]: Date` exactly as it would if both came from
/// one object — and nothing inhabits that. Only cross-branch pairs are checked: each branch has
/// already been checked against itself, and reporting a pair twice would say the same thing twice.
///
/// A `$ref` branch is followed, because the merged type declares the members it names just as an
/// inline branch's are declared. Refs already open are skipped, which terminates a recursive schema.
fn collect_merged_index_signature_refusals(
    emitter: &Emitter<'_, '_>,
    facts: &TransformFacts<'_>,
    node: &SchemaNode,
    out: &mut Vec<Diagnostic>,
) {
    let SchemaNode::AllOf { branches, .. } = node else {
        return;
    };
    let mut objects = Vec::new();
    collect_merged_objects(emitter, branches, &mut BTreeSet::new(), &mut objects);
    let mut merged: Vec<_> = objects
        .iter()
        .map(|(properties, additional_properties, meta)| {
            (
                *properties,
                &meta.source,
                index_signatures(facts, additional_properties, meta),
            )
        })
        .collect();
    // The same fast-reject the single-object check makes, over the merge: no converting signature
    // anywhere in it means nothing here can disagree with a transform, and nothing is rendered.
    if !merged
        .iter()
        .any(|(_, _, signatures)| signatures.iter().any(|signature| signature.converts))
    {
        return;
    }
    for (_, _, signatures) in &mut merged {
        render_signatures(emitter, signatures);
    }
    for (index, (_, source, signatures)) in merged.iter().enumerate() {
        for (other_index, (properties, _, others)) in merged.iter().enumerate() {
            if other_index == index {
                continue;
            }
            refuse_property_conflicts(emitter, signatures, properties, source, out);
            // One direction only, so the two branches do not each report the same disagreement.
            if other_index > index {
                for signature in signatures {
                    for other in others {
                        refuse_merged_signature_pair(emitter.model, signature, other, source, out);
                    }
                }
            }
        }
    }
}

/// Refuses two index signatures in different branches of one `allOf` whose key spaces overlap and
/// whose types disagree.
///
/// Narrower than the single-object rule on purpose, and the difference is real rather than a
/// concession. Within one object the emitted conversion is *one* pass whose chain of key tests can
/// select only one pattern, so two that convert are refused even when they agree — the pass would
/// have to pick. Across branches each contributes its own pass, both run over the original value,
/// and two that produce the same type produce the same value for every key they share, whichever
/// runs last. Only a disagreement is unresolvable, and that is what this refuses: a document where
/// one branch says a key is a `Date` and another says it is a `string` declares a type nothing
/// inhabits, and the emitted passes would silently pick one.
fn refuse_merged_signature_pair(
    model: &EmissionModel<'_>,
    signature: &IndexSignature<'_>,
    other: &IndexSignature<'_>,
    source: &SourceRef,
    out: &mut Vec<Diagnostic>,
) {
    if !keys_overlap(signature.key, other.key)
        || (!signature.converts && !other.converts)
        || signature.rendered == other.rendered
    {
        return;
    }
    let refused = RefusedTransforms::of(model, [signature.schema, other.schema]);
    out.push(source_diagnostic(
        CODE_UNCONVERTIBLE_TRANSFORM,
        format!(
            "{} types the keys it shares with {} in another branch of this allOf as '{}' while that one types them as '{}', and {} is bound to one of them; give them the same type, or {}",
            signature.label,
            other.label,
            signature.rendered,
            other.rendered,
            refused.transform(),
            refused.advice()
        ),
        source,
    ));
}

/// Refuses an `allOf` branch that rebuilds the whole value while declaring an *optional* property
/// that converts.
///
/// A rebuilt branch is spread over `...value`, and for an optional key that spread unions rather
/// than overrides: the branch's `at?: Date` lands beside the value's own `at?: string` as
/// `Date | string`, which assigns to neither surface. Only a branch that contributes its keys one
/// at a time can shed the wire key first, and a branch with no keys to give — a union — cannot.
/// Nothing inhabits what the document declares, so this is refused on the same rule as a declared
/// property disagreeing with an index signature, rather than emitted as code `tsc` rejects.
fn collect_whole_value_base_refusals(
    emitter: &Emitter<'_, '_>,
    facts: &TransformFacts<'_>,
    node: &SchemaNode,
    out: &mut Vec<Diagnostic>,
) {
    let SchemaNode::AllOf { branches, .. } = node else {
        return;
    };
    for branch in branches {
        if !rebuilds_whole_value(emitter, facts, branch) {
            continue;
        }
        let mut walked = BTreeSet::new();
        if let Some(name) = optional_converting_property(emitter, facts, branch, &mut walked) {
            let advice = RefusedTransforms::of(emitter.model, [branch]).advice();
            out.push(source_diagnostic(
                CODE_UNCONVERTIBLE_TRANSFORM,
                format!(
                    "this branch converts as a whole value and declares '{name}' optional, so its converted value is spread beside the unconverted one and the merged property types as both; require '{name}', give the branch a declared object shape, or {advice}"
                ),
                &branch.meta().source,
            ));
        }
    }
}

/// Whether an `allOf` branch converts by rebuilding the whole value rather than by contributing its
/// keys — the `ObjectParts::bases` shape, on the same test `collect_parts` applies.
///
/// A branch whose reference cycles back on itself also becomes a base, and this does not say so: it
/// would have to carry the walk's ref stack to know. Under-reporting is the safe side, and that
/// document is uninhabitable for its own reasons.
fn rebuilds_whole_value(
    emitter: &Emitter<'_, '_>,
    facts: &TransformFacts<'_>,
    branch: &SchemaNode,
) -> bool {
    if !facts.reaches(branch) {
        return false;
    }
    match branch {
        SchemaNode::Object { .. } | SchemaNode::AllOf { .. } => false,
        SchemaNode::Ref { target, .. } if !branch.meta().nullable => emitter
            .model
            .schema_target(&target.source_id, &target.json_pointer)
            .filter(|resolved| resolved.transforms)
            .is_some_and(|resolved| {
                !matches!(
                    &emitter.model.analyzed.ir.schemas[resolved.index].schema,
                    SchemaNode::Object { .. } | SchemaNode::AllOf { .. }
                )
            }),
        _ => true,
    }
}

/// The branches a composition declares its shape through, or `None` for a node that declares its
/// own. `union_parts` answers the same question for the two that carry a discriminator.
fn composed_branches(node: &SchemaNode) -> Option<&[SchemaNode]> {
    match node {
        SchemaNode::AllOf { branches, .. } => Some(branches),
        _ => union_parts(node).map(|(branches, _)| branches),
    }
}

/// The first optional property that converts anywhere under `node`'s own declared shape, following
/// `$ref` and composed branches. A required one is not reported: a required key in a spread
/// overrides the value's own rather than unioning with it, which is why that shape compiles.
fn optional_converting_property(
    emitter: &Emitter<'_, '_>,
    facts: &TransformFacts<'_>,
    node: &SchemaNode,
    walked: &mut BTreeSet<usize>,
) -> Option<String> {
    if let SchemaNode::Object { properties, .. } = node {
        return properties
            .iter()
            .find(|(_, schema, meta)| !meta.required && facts.reaches(schema))
            .map(|(name, _, _)| name.clone());
    }
    if let SchemaNode::Ref { target, .. } = node {
        let resolved = emitter
            .model
            .schema_target(&target.source_id, &target.json_pointer)
            .filter(|resolved| walked.insert(resolved.index))?;
        let resolved = &emitter.model.analyzed.ir.schemas[resolved.index].schema;
        return optional_converting_property(emitter, facts, resolved, walked);
    }
    // Anything else declares its properties through branches or declares none, and a node with no
    // branches yields an empty iterator rather than needing an arm of its own.
    composed_branches(node)
        .into_iter()
        .flatten()
        .find_map(|branch| optional_converting_property(emitter, facts, branch, walked))
}

/// One object an `allOf` contributes to the merged type: what it declares, what its index
/// signatures come from, and where a refusal about it points. Destructured where it is collected,
/// so no reader of the list has to re-establish that these are objects.
type MergedObject<'schema> = (
    &'schema [(String, SchemaNode, PropMeta)],
    &'schema AdditionalProperties,
    &'schema SchemaMeta,
);

/// Every object an `allOf`'s branches contribute to the merged type, following `$ref`.
fn collect_merged_objects<'schema>(
    emitter: &Emitter<'_, 'schema>,
    branches: &'schema [SchemaNode],
    walked: &mut BTreeSet<usize>,
    out: &mut Vec<MergedObject<'schema>>,
) {
    for branch in branches {
        match branch {
            SchemaNode::Object {
                properties,
                additional_properties,
                meta,
                ..
            } => out.push((properties, additional_properties, meta)),
            SchemaNode::AllOf {
                branches: nested, ..
            } => collect_merged_objects(emitter, nested, walked, out),
            SchemaNode::Ref { target, .. } => {
                let Some(resolved) = emitter
                    .model
                    .schema_target(&target.source_id, &target.json_pointer)
                    .filter(|resolved| !walked.contains(&resolved.index))
                else {
                    continue;
                };
                walked.insert(resolved.index);
                let node = &emitter.model.analyzed.ir.schemas[resolved.index].schema;
                collect_merged_objects(emitter, std::slice::from_ref(node), walked, out);
            }
            _ => continue,
        }
    }
}

/// Whether two index signatures can type one key. `None` is `additionalProperties`, whose emitted
/// key type is `string` and so overlaps everything.
///
/// Two prefixes overlap only when one extends the other; every other pair of forms admits a key
/// built by concatenation — `x-` and `-at` share `x--at`.
fn keys_overlap(left: Option<&PatternPropertyKey>, right: Option<&PatternPropertyKey>) -> bool {
    match (left, right) {
        (Some(PatternPropertyKey::Prefix(left)), Some(PatternPropertyKey::Prefix(right))) => {
            left.starts_with(right.as_str()) || right.starts_with(left.as_str())
        }
        _ => true,
    }
}

/// Whether one index signature types the key a declared property occupies — the same test the
/// emitted template-literal key performs.
fn key_matches(key: Option<&PatternPropertyKey>, name: &str) -> bool {
    match key {
        None | Some(PatternPropertyKey::All) => true,
        Some(PatternPropertyKey::Prefix(prefix)) => name.starts_with(prefix.as_str()),
        Some(PatternPropertyKey::Contains(infix)) => name.contains(infix.as_str()),
    }
}

/// Refuses every position that reaches a transform the client pipeline cannot carry.
///
/// The emitted codecs convert one payload per position, keyed on the type that position declares.
/// A decoded multipart response payload and a non-literal request discriminant declare shapes the
/// operation codecs cannot carry. They are refused here because emitting nothing for them would put
/// a wire string behind a type that promises a `Date`.
fn unconvertible_transform_diagnostics(
    model: &EmissionModel<'_>,
    plan: &OperationPlan,
    diagnostics: &mut Vec<Diagnostic>,
) {
    body_transform_refusals(model, plan.body_plan.as_ref(), diagnostics);
    for response in &plan.response_table {
        if !matches!(response.payload, PayloadDisposition::Payload) {
            continue;
        }
        for entry in &response.media {
            // A JSON Lines, JSON text sequence or JSON-data SSE item an int64 reaches is parsed a second time with the lossless reviver its descriptor carries, and its check revives the exact tokens before it decodes, so none is refused.
            // A converting part stream converts each part as a JSON sequence converts each item, and a JSON part is parsed again with the reviver the same way; an int64 is lost only where its part does not decode it exactly (`decodes_int64_exactly`), as a text part whose schema admits no int64 as its one number reads it as a string or a `number`.
            if let Some(MultipartResponsePlan::Stream {
                converts: true,
                slot,
                ..
            }) = &entry.multipart
                && loses_int64(model, &slot.shape, true)
            {
                diagnostics.push(source_diagnostic(
                    CODE_UNCONVERTIBLE_TRANSFORM,
                    format!(
                        "response '{}' entry '{}': the multipart item schema applies an int64 transform, but the part stream decoder reads a text part as its digits only where its schema admits an int64 as its one number and no string or only a closed set of strings, so it cannot preserve unsafe integer tokens in a text part; set the integer representation back to number",
                        response.match_key, entry.media,
                    ),
                    &entry.source,
                ));
            }
            if let Some((transforms, advice)) = multipart_response_transform_terms(model, entry) {
                let decoded = match entry.multipart {
                    Some(MultipartResponsePlan::Positional(_)) => "array",
                    Some(MultipartResponsePlan::Stream { .. }) => "stream of items",
                    _ => "object",
                };
                diagnostics.push(source_diagnostic(
                    CODE_UNCONVERTIBLE_TRANSFORM,
                    format!(
                        "response '{}' entry '{}' applies {transforms}, but its payload is the {decoded} its parts decode to rather than the shape its schema renders, and no emitted codec converts that {decoded}; {advice}",
                        response.match_key, entry.media
                    ),
                    &entry.source,
                ));
            }
        }
    }
}

/// Whether a multipart-decoded response entry exposes a transformed application value.
///
/// Only multipart entries reach a refusal now: every other payload is converted by a codec keyed on
/// what it declares — the status-wide alias, or the entry's own pair when the branch narrows by
/// `contentType`. A multipart payload is the object its parts decode to, which is not what any
/// schema renders, so no pair names it. Binary parts render `Uint8Array` and never reach their
/// schema, so they cannot put a wire string behind a `Date` either.
/// A converting multipart part stream is the exception: each part is converted on its own, as an event of a stream is.
/// An int64 a text part decodes to the bigint its digits spell (`decodes_int64_exactly`) needs no codec, since the part decoder already makes it the value its type declares, and neither does one a JSON part's hook converts (`response_part_codecs`).
fn multipart_response_transform_terms(
    model: &EmissionModel<'_>,
    entry: &ResponseMediaPlan,
) -> Option<(String, String)> {
    let (shapes, buffered) = match entry.multipart.as_ref()? {
        plan @ (MultipartResponsePlan::Named(_) | MultipartResponsePlan::Positional(_)) => {
            (super::client::response_plan_shapes(plan), true)
        }
        // A converting stream converts each part through its own codec, and only the int64 it cannot preserve is refused, above; an unchecked one binds no per-part hook at all, and a part decoded otherwise than its media type writes it is no value of its item schema.
        MultipartResponsePlan::Stream { converts: true, .. } => return None,
        MultipartResponsePlan::Stream { slot, .. } => (vec![&slot.shape], false),
    };
    let shapes = shapes
        .into_iter()
        .filter(|shape| shape.payload != MultipartResponsePayload::Binary)
        .collect::<Vec<_>>();
    // An int64 a text part decodes from its digits is no loss (`loses_int64`), and neither is one a JSON part's hook revives from its lossless parse; an unchecked part stream binds no hook, so its JSON part still loses one.
    let refused = RefusedTransforms {
        int64: shapes.iter().any(|shape| {
            if buffered {
                buffered_part_loses_int64(model, shape)
            } else {
                loses_int64(model, shape, false)
            }
        }),
        ..RefusedTransforms::of(model, shapes.iter().map(|shape| &shape.schema))
    };
    (refused.date_time || refused.int64)
        .then(|| (refused.transform().to_owned(), refused.advice().to_owned()))
}

/// Which transforms a refusal names, so its message names the one that applies and the setting
/// that lifts it rather than a date/time transform an int64 alone set off.
#[derive(Clone, Copy, Default)]
struct RefusedTransforms {
    date_time: bool,
    int64: bool,
}

impl RefusedTransforms {
    fn of<'schema>(
        model: &EmissionModel<'_>,
        schemas: impl IntoIterator<Item = &'schema SchemaNode>,
    ) -> Self {
        schemas
            .into_iter()
            .fold(Self::default(), |refused, schema| Self {
                date_time: refused.date_time
                    || super::client::reaches_non_integer_transform(model, schema),
                int64: refused.int64
                    || model
                        .transform_facts()
                        .reaches_kind(schema, TransformKind::IntegerBigInt),
            })
    }

    /// Adds what one request body plan converts, by the rule the client converts it by: a form field
    /// carries an int64 conversion only where its media is JSON, and sends a `bigint` as its digits
    /// otherwise.
    fn with_request_body(self, model: &EmissionModel<'_>, plan: &BodyPlan) -> Self {
        match plan {
            BodyPlan::Json {
                schema: Some(schema),
                ..
            } => Self::of(model, [schema]).or(self),
            BodyPlan::FormUrlencoded { fields, .. } | BodyPlan::Multipart { fields, .. } => fields
                .iter()
                .filter(|field| super::client::form_field_transforms(model, field))
                .fold(self, |refused, field| {
                    let converted = Self::of(model, [&field.schema]);
                    refused.or(Self {
                        int64: converted.int64 && super::client::form_field_encodes_int64(field),
                        ..converted
                    })
                }),
            _ => self,
        }
    }

    const fn or(self, other: Self) -> Self {
        Self {
            date_time: self.date_time || other.date_time,
            int64: self.int64 || other.int64,
        }
    }

    /// The values the transforms convert, as a message's "date/time values" names them.
    const fn values(self) -> &'static str {
        match (self.date_time, self.int64) {
            (true, true) => "date/time and int64",
            (false, true) => "int64",
            (_, false) => "date/time",
        }
    }

    const fn transform(self) -> &'static str {
        match (self.date_time, self.int64) {
            (true, true) => "a date/time transform and an int64 transform",
            (false, true) => "an int64 transform",
            (_, false) => "a date/time transform",
        }
    }

    /// The settings that lift the refusal.
    const fn advice(self) -> &'static str {
        match (self.date_time, self.int64) {
            (true, true) => {
                "set the representation back to string and set the integer representation back to number"
            }
            (false, true) => "set the integer representation back to number",
            (_, false) => "set the representation back to string",
        }
    }
}

/// Whether a part of a multipart response decoded by name or by position loses an int64 whatever its date/time values do: a part that may decode as JSON (`part_may_decode_json`) is parsed again with the lossless reviver and takes a hook wherever it reaches no date/time transform (`hooked_part_schema`), so its int64 alone would convert, and a nested part loses one where a part of its own body does.
/// A part reaching a date/time is refused for that, and this decides only whether the refusal names the int64 transform too.
fn buffered_part_loses_int64(model: &EmissionModel<'_>, shape: &MultipartResponseShape) -> bool {
    match &shape.nested {
        Some(nested) => super::client::response_plan_shapes(nested)
            .into_iter()
            .filter(|shape| shape.payload != MultipartResponsePayload::Binary)
            .any(|shape| buffered_part_loses_int64(model, shape)),
        None => loses_int64(model, shape, super::client::part_may_decode_json(shape)),
    }
}

/// Whether a received part reaches an int64 that neither its decoded value nor its lossless value carries exactly, so no codec makes its value the one its type declares.
/// `json_revived` says whether the decoder parses a JSON part again with the lossless reviver and converts it, as a part stream does and a buffered decoder does for a part that takes a hook.
fn loses_int64(
    model: &EmissionModel<'_>,
    shape: &MultipartResponseShape,
    json_revived: bool,
) -> bool {
    model
        .transform_facts()
        .reaches_kind(&shape.schema, TransformKind::IntegerBigInt)
        && !decodes_int64_exactly(shape, json_revived)
}

/// Whether a part decodes its int64 exactly, under every media it may arrive as.
/// A text part does where its scalar reads an int64 as the bigint its digits spell (`ScalarPartKind::admits_int64`), and a JSON part does only where `json_revived`, since a plain `JSON.parse` rounds an unsafe integer.
/// A part selecting among its declared media does where its JSON side is revived and its text side, if it has one, reads an int64.
/// A binary part carries no number, a wire part reaches none, and a nested part is judged by the parts of its own body (`buffered_part_loses_int64`), or refused through its outer slot in a part stream.
fn decodes_int64_exactly(shape: &MultipartResponseShape, json_revived: bool) -> bool {
    if shape.nested.is_some() {
        return false;
    }
    let text_reads_int64 = shape.scalar.is_some_and(ScalarPartKind::admits_int64);
    match shape.payload {
        // A wire part's schema is unconstrained and a binary part carries bytes, so neither has a scalar to read an int64 from.
        MultipartResponsePayload::Text
        | MultipartResponsePayload::Wire
        | MultipartResponsePayload::Binary => text_reads_int64,
        MultipartResponsePayload::Json => json_revived,
        MultipartResponsePayload::Selected => {
            json_revived
                && (text_reads_int64
                    || shape
                        .selected
                        .iter()
                        .all(|(_, payload)| *payload != PayloadKind::Text))
        }
    }
}

fn body_transform_refusals(
    model: &EmissionModel<'_>,
    plan: Option<&BodyPlan>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    match plan {
        Some(
            body @ (BodyPlan::FormUrlencoded { fields, .. } | BodyPlan::Multipart { fields, .. }),
        ) => {
            let multipart = matches!(body, BodyPlan::Multipart { .. });
            for field in fields {
                // A nested multipart part is framed from the caller's value as it is, so a date/time value it carries reaches its encoder unconverted; its int64 values are converted by the codec of each part that can be sent as JSON (`request_slot_codecs`), and a text part sends a `bigint` as its digits.
                if field.nested.is_some() && super::client::form_field_transforms(model, field) {
                    diagnostics.push(source_diagnostic(
                        CODE_UNCONVERTIBLE_TRANSFORM,
                        format!(
                            "multipart field '{}' is a nested multipart part that applies a date/time conversion its encoder does not carry through; set the representation back to string",
                            field.name,
                        ),
                        &field.source,
                    ));
                }
                if !super::client::mixes_json_and_non_json(field)
                    || !model
                        .transform_facts()
                        .reaches_kind(&field.schema, TransformKind::IntegerBigInt)
                {
                    continue;
                }
                // A multipart part sent as JSON runs its own codec over its int64 values, but that codec converts nothing else, while the operation encoder converts a date/time value it carries whatever its media; a urlencoded field has no codec of its own.
                if !multipart {
                    diagnostics.push(source_diagnostic(
                        CODE_UNCONVERTIBLE_TRANSFORM,
                        format!(
                            "form field '{}' mixes JSON and non-JSON media while its schema applies an int64 transform, so no single field encoder can preserve both payloads; split the field media, or set the integer representation back to number",
                            field.name,
                        ),
                        &field.source,
                    ));
                } else if super::client::reaches_non_integer_transform(model, &field.schema) {
                    diagnostics.push(source_diagnostic(
                        CODE_UNCONVERTIBLE_TRANSFORM,
                        format!(
                            "form field '{}' mixes JSON and non-JSON media while its schema applies a date/time transform, which the codec of its JSON payload does not carry through; split the field media, or set the representation back to string",
                            field.name,
                        ),
                        &field.source,
                    ));
                }
            }
        }
        // A part encoded by position is sent as the caller supplies it, so a date/time value it carries reaches its encoder unconverted; its int64 values are converted by its own codec where it is sent as JSON, and sent as their digits where it is sent as text.
        Some(BodyPlan::PositionalMultipart { media, parts, .. }) => {
            for (index, part) in parts.prefix.iter().chain(&parts.rest).enumerate() {
                if super::client::form_field_transforms(model, &part.value) {
                    let slot = if index < parts.prefix.len() {
                        format!("part {index}")
                    } else {
                        "every part past the prefix".to_owned()
                    };
                    diagnostics.push(source_diagnostic(
                        CODE_UNCONVERTIBLE_TRANSFORM,
                        format!(
                            "request body '{media}' is encoded by position, and {slot} applies a date/time conversion its encoder does not carry through; set the representation back to string"
                        ),
                        &part.value.source,
                    ));
                }
            }
        }
        Some(BodyPlan::ContentTypeDiscriminated { arms, all_concrete }) => {
            if !all_concrete
                && arms.len() > 1
                && let Some(arm) = arms
                    .iter()
                    .find(|arm| super::client::request_body_transforms(model, Some(&arm.plan)))
            {
                let refused = arms
                    .iter()
                    .fold(RefusedTransforms::default(), |refused, arm| {
                        refused.with_request_body(model, &arm.plan)
                    });
                diagnostics.push(source_diagnostic(
                    CODE_UNCONVERTIBLE_TRANSFORM,
                    format!(
                        "a content-type-discriminated request body mixes media ranges with multiple arms, so its string contentType cannot select one {} conversion; use concrete media types, or {}",
                        refused.values(),
                        refused.advice()
                    ),
                    &arm.source,
                ));
            }
            for arm in arms {
                body_transform_refusals(model, Some(&arm.plan), diagnostics);
            }
        }
        // An OpenAPI 3.2 sequential body's items are framed after dispatch, and only the int64 values of a JSON item or of an event's JSON data are converted first (`request_slot_codecs`), so a `bigint` anywhere else the wire type admits would only fail mid-stream: a text event's `data` and `retry` cannot take one, and an item whose date/time values stay unconverted cannot have its int64 values converted either.
        Some(
            BodyPlan::TopLevelStream {
                media,
                items: Some(items),
                source,
            }
            | BodyPlan::Sequence {
                media,
                items,
                source,
            },
        ) if model
            .transform_facts()
            .reaches_kind(&items.schema, TransformKind::IntegerBigInt)
            && !super::client::request_items_encode_int64(model, items.kind, &items.schema)
            && !super::client::request_items_frame_int64(model, items.kind, &items.schema) =>
        {
            let message = if matches!(items.kind, SequenceKind::SseText { .. })
                && model.text_event_int64(&items.schema) != Some(TextEventInt64::DateTime)
            {
                format!(
                    "request body '{media}': the item schema applies an int64 transform to the event's data, event or retry field, but {}; set the integer representation back to number",
                    request_item_framing(items.kind)
                )
            } else {
                format!(
                    "request body '{media}': the item schema applies a date/time transform, but {}; set the representation back to string",
                    request_item_framing(items.kind)
                )
            };
            diagnostics.push(source_diagnostic(
                CODE_UNCONVERTIBLE_TRANSFORM,
                message,
                source,
            ));
        }
        // The parts of an OpenAPI 3.2 multipart stream are framed after dispatch as the caller supplies them, as a part encoded by position is, so a date/time value one carries reaches its encoder unconverted, while its int64 values are converted as a part encoded by position converts them.
        Some(BodyPlan::MultipartSequence { media, part, .. })
            if super::client::form_field_transforms(model, &part.value) =>
        {
            diagnostics.push(source_diagnostic(
                CODE_UNCONVERTIBLE_TRANSFORM,
                format!(
                    "request body '{media}': the item schema applies a date/time conversion, but {}; set the representation back to string",
                    request_item_framing(SequenceKind::Multipart)
                ),
                &part.value.source,
            ));
        }
        _ => {}
    }
}

/// How an OpenAPI 3.2 sequential request body frames each item, which is why a conversion its item schema applies never reaches the wire.
fn request_item_framing(kind: SequenceKind) -> &'static str {
    match kind {
        SequenceKind::JsonLines | SequenceKind::JsonSeq => {
            "each item is framed with JSON.stringify after a codec that converts only its int64 values"
        }
        SequenceKind::SseJson => {
            "each event's data is framed with JSON.stringify after a codec that converts only its int64 values"
        }
        SequenceKind::SseText { .. } => {
            "each event is framed from its data, event, id and retry fields as text, where data and event are strings and retry a safe integer"
        }
        SequenceKind::Multipart => {
            "each part is framed as the caller supplies it, so its encoder does not carry the conversion through"
        }
    }
}

/// Emits the transform artifact's files, or nothing when no representation transforms.
pub(crate) fn emit_transform_from_model(
    model: &EmissionModel<'_>,
    registrar: &mut Registrar<'_>,
    client: &ClientModel,
) -> Vec<GeneratedFile> {
    if !model.transform_facts().enabled() {
        return Vec::new();
    }
    let mut refusals = Vec::new();
    {
        // Borrows the model read-only through an emitter that is dropped before the sink is written,
        // the same shape the validators artifact uses for its reject walk.
        let emitter = Emitter::new(model);
        let facts = emitter.model.transform_facts();
        let ir = &emitter.model.analyzed.ir;
        for schema in &ir.schemas {
            collect_union_refusals(&emitter, facts, &schema.schema, &mut refusals);
        }
        for plan in &client.operations {
            unconvertible_transform_diagnostics(emitter.model, plan, &mut refusals);
        }
        // Only the operations the client plans get codecs, so a union inline in one it omits refuses nothing; a component it names is still walked above.
        for operation in client
            .operations
            .iter()
            .map(|plan| &ir.operations[plan.operation_index])
        {
            for schema in operation.parameter_schemas() {
                collect_union_refusals(&emitter, facts, schema, &mut refusals);
            }
            for media in operation
                .request_body
                .iter()
                .flat_map(|body| &body.media_types)
                .chain(
                    operation
                        .responses
                        .iter()
                        .flat_map(|response| &response.media_types),
                )
            {
                collect_union_refusals(&emitter, facts, &media.schema, &mut refusals);
            }
        }
    }
    // One node can be reached by more than one walk — a nested `allOf` is visited in its own right
    // and again flattened into its parent's merge — and the same refusal said twice reads as two
    // problems with the document rather than one.
    let mut seen = BTreeSet::new();
    refusals.retain(|refusal: &Diagnostic| {
        seen.insert((
            refusal.code,
            refusal.message.clone(),
            refusal.source_id.clone(),
            refusal.json_pointer.clone(),
        ))
    });
    let mut pairs = Vec::new();
    let mut operation_pairs = Vec::new();
    {
        let emitter = Emitter::new(model);
        for allocated in &emitter.model.analyzed.schema_names {
            if let Some(file) =
                emit_component_pairs(&emitter, allocated.schema_index, &allocated.name)
            {
                pairs.push((
                    file,
                    emitter.model.analyzed.ir.schemas[allocated.schema_index]
                        .source
                        .clone(),
                ));
            }
        }
        for plan in &client.operations {
            let operation_index = plan.operation_index;
            let Some(allocated) = emitter
                .model
                .analyzed
                .operation_names
                .iter()
                .find(|allocated| allocated.operation_index == operation_index)
            else {
                continue;
            };
            let Some(file_base) = emitter.model.operation_files[operation_index].as_deref() else {
                continue;
            };
            let operation = &emitter.model.analyzed.ir.operations[operation_index];
            if let Some(file) =
                emit_operation_pairs(&emitter, operation, plan, &allocated.name, file_base)
            {
                operation_pairs.push((file, operation.source.clone()));
            }
        }
        refusals.extend(emitter.deferred_diagnostics.take());
    }
    registrar.sink.extend(refusals);
    let extension = import_extension(model);
    let result_module = super::render_ts_string(&relative_import(
        &format!("{}/{TRANSFORM_SUBDIR}/result.ts", model.dirs.client),
        &[model.dirs.runtime, "result"],
        &extension,
    ));
    let header = model.header();
    let mut files = vec![
        transform_file(
            model,
            registrar,
            "runtime.ts",
            rewrite_relative_ts_imports(
                super::strip_temporal_reference(
                    TRANSFORM_RUNTIME_TS,
                    model.consumer_provides_temporal,
                ),
                &model.config.emit.import_extension,
            ),
        ),
        transform_file(
            model,
            registrar,
            "result.ts",
            format!(
                "{header}export {{ TransformError }} from {result_module};\nexport type {{ ApplicationPath, SourcePointer }} from {result_module};\n"
            ),
        ),
    ];
    for (file, source) in pairs {
        registrar.register_path(&file.relative_path, &source);
        files.push(file);
    }
    for (file, source) in operation_pairs {
        registrar.register_path(&file.relative_path, &source);
        files.push(file);
    }
    files
}

fn transform_file(
    model: &EmissionModel<'_>,
    registrar: &mut Registrar<'_>,
    file_name: &str,
    content: String,
) -> GeneratedFile {
    let relative_path = format!("{}/{TRANSFORM_SUBDIR}/{file_name}", model.dirs.client);
    let asset_source = model
        .analyzed
        .ir
        .schemas
        .first()
        .map(|schema| schema.source.clone())
        .unwrap_or_default();
    registrar.register_path(&relative_path, &asset_source);
    GeneratedFile {
        relative_path,
        content,
    }
}

// --- pair modules ------------------------------------------------------------------------------

/// The name a kernel import is bound to in the module being rendered — its own, unless the module
/// declares that identifier and `assign_import_aliases` had to rename the import.
fn local_import_name(name: &str, aliases: &HashMap<String, String>) -> String {
    aliases
        .get(name)
        .cloned()
        .unwrap_or_else(|| name.to_owned())
}

/// Every name a codec module imports from the compiler's own modules, as the shape
/// `assign_import_aliases` reads. Rendered against the module's declarations, so a document that
/// names a component `Instant` or `ApplicationPath` gets the *import* renamed rather than being
/// refused: the identifier is the compiler's, and the rename is file-local.
fn transform_module_imports() -> BTreeMap<String, BTreeSet<String>> {
    let mut imports = BTreeMap::new();
    imports.insert(
        "result".to_owned(),
        BTreeSet::from(["ApplicationPath".to_owned()]),
    );
    let mut kernel = BTreeSet::new();
    for direction in [Direction::Decode, Direction::Encode] {
        for kind in [
            TransformKind::DateTimeDate,
            TransformKind::DateTimeInstant,
            TransformKind::DatePlainDate,
            TransformKind::IntegerBigInt,
        ] {
            let codec = direction
                .codec(kind)
                .expect("decode and encode have a codec for every transform kind");
            kernel.insert(codec.to_owned());
        }
    }
    kernel.insert("losslessInt64".to_owned());
    kernel.insert("withLosslessJson".to_owned());
    imports.insert("runtime".to_owned(), kernel);
    imports
}

/// The sibling codec imports as alias assignment reads them. They ride one synthetic key because
/// only the names are read — the key names a module for a reader of this function and nothing else.
///
/// Deliberately a *separate* assignment from the kernel's. One name can arrive from both: in
/// Temporal mode a component called `Instant` gives this module a sibling `decodeInstant` while the
/// kernel exports one too. The kernel's assignment already yields to that — the pre-seeding below
/// puts the sibling's name in its declared set — and running both through one map would hand the
/// sibling the kernel's alias as well, so the module would bind one identifier twice.
fn sibling_alias_imports(siblings: &BTreeSet<String>) -> BTreeMap<String, BTreeSet<String>> {
    if siblings.is_empty() {
        return BTreeMap::new();
    }
    BTreeMap::from([("components".to_owned(), siblings.clone())])
}

/// The local name every kernel import took, so a sibling codec never picks a binding one of them
/// already holds.
fn kernel_local_names(
    module_imports: &BTreeMap<String, BTreeSet<String>>,
    kernel: &HashMap<String, String>,
) -> Vec<String> {
    module_imports
        .values()
        .flatten()
        .map(|name| local_import_name(name, kernel))
        .collect()
}

/// The two local-binding maps a codec module renders through, kept apart for the reason
/// `sibling_alias_imports` gives and travelling together because every render site needs both.
struct ModuleAliases {
    /// The local binding each kernel import took. Empty in every module whose own declarations
    /// leave the kernel names free, which is all but a handful.
    kernel: HashMap<String, String>,
    /// The local binding each sibling codec import took, which is likewise empty almost everywhere.
    siblings: HashMap<String, String>,
}

/// Every sibling codec a rendered module imports. An operation module imports only components, so
/// none of these can be one of its own declarations arriving back as an import.
fn sibling_import_names(pair_imports: &BTreeMap<String, BTreeSet<String>>) -> BTreeSet<String> {
    pair_imports.values().flatten().cloned().collect()
}

/// One codec module's rendered function bodies and everything the walk pulled in on the way.
#[derive(Default)]
struct RenderedPairs {
    bodies: String,
    pointers: Vec<SourceRef>,
    helpers: BTreeSet<&'static str>,
    pair_imports: BTreeMap<String, BTreeSet<String>>,
}

/// Renders one component's codecs under `aliases`, kept separate from the module's imports and
/// header so the two read as the two things they are.
fn render_component_pairs(
    emitter: &Emitter<'_, '_>,
    index: usize,
    name: &str,
    aliases: &ModuleAliases,
) -> RenderedPairs {
    let schema = &emitter.model.analyzed.ir.schemas[index];
    // Infallible for the same reason `emit_component_pairs` gives: its caller already resolved it.
    let target = emitter
        .model
        .schema_target(&schema.source.source_id, &schema.source.json_pointer)
        .expect("a component with an allocated file has a registered target");
    let path_type = local_import_name("ApplicationPath", &aliases.kernel);
    let mut rendered = RenderedPairs::default();
    for position in [
        TypePosition::Neutral,
        TypePosition::Request,
        TypePosition::Response,
    ] {
        let Some(wire) = target.wire_export(position) else {
            continue;
        };
        let application = target.variant_name(position);
        let export_name = if position == TypePosition::Neutral {
            name.to_owned()
        } else {
            application.clone()
        };
        for direction in [Direction::Decode, Direction::Encode] {
            let mut builder = PairBuilder::new(emitter, position, aliases);
            builder.pointers = rendered.pointers;
            builder.helpers = rendered.helpers;
            builder.pair_imports = rendered.pair_imports;
            let expression = builder
                .convert(&schema.schema, direction, "value", "path", Frame::ROOT)
                .unwrap_or("value".to_owned());
            rendered.pointers = builder.pointers;
            rendered.helpers = builder.helpers;
            rendered.pair_imports = builder.pair_imports;
            let (parameter, returns) = if direction == Direction::Decode {
                (wire.as_str(), application.as_str())
            } else {
                (application.as_str(), wire.as_str())
            };
            rendered.bodies.push_str(&format!(
                "\nexport function {}{}(value: {parameter}, path: {path_type} = []): {returns} {{\n  return {expression};\n}}\n",
                direction.prefix(),
                export_name,
            ));
        }
        if super::client::reaches_non_integer_transform(emitter.model, &schema.schema) {
            let mut builder = PairBuilder::new(emitter, position, aliases);
            builder.pointers = rendered.pointers;
            builder.helpers = rendered.helpers;
            builder.pair_imports = rendered.pair_imports;
            builder.non_json_encode = true;
            builder.inline_non_json_refs = true;
            builder.inlining.push(index);
            let expression = builder
                .convert(
                    &schema.schema,
                    Direction::Encode,
                    "value",
                    "path",
                    Frame::ROOT,
                )
                .unwrap_or("value".to_owned());
            rendered.pointers = builder.pointers;
            rendered.helpers = builder.helpers;
            rendered.pair_imports = builder.pair_imports;
            rendered.bodies.push_str(&format!(
                "\nexport function encode{export_name}NonJson(value: {application}, path: {path_type} = []): {wire} {{\n  return {expression};\n}}\n"
            ));
        }
        if emitter
            .model
            .transform_facts()
            .reaches_kind(&schema.schema, TransformKind::IntegerBigInt)
        {
            let mut builder = PairBuilder::new(emitter, position, aliases);
            builder.pointers = rendered.pointers;
            builder.helpers = rendered.helpers;
            builder.pair_imports = rendered.pair_imports;
            let expression = builder
                .convert(
                    &schema.schema,
                    Direction::Revive,
                    "value",
                    "path",
                    Frame::ROOT,
                )
                .unwrap_or("value".to_owned());
            rendered.pointers = builder.pointers;
            rendered.helpers = builder.helpers;
            rendered.pair_imports = builder.pair_imports;
            rendered.bodies.push_str(&format!(
                "\nexport function revive{}({}: {wire}, path: {path_type} = []): {wire} {{\n  return {expression};\n}}\n",
                export_name,
                revive_parameter(&expression),
            ));
        }
    }
    rendered
}

/// The name a reviver's wire-value parameter is declared under.
fn revive_parameter(expression: &str) -> &'static str {
    if reads(expression, "value") {
        "value"
    } else {
        "_value"
    }
}

/// The name a parameter is declared under: itself where `expression` reads it, and underscored
/// otherwise.
///
/// A revive walk reads the wire value everywhere except at a bare int64 site, which reads its exact
/// token from the lossless parse by path alone; there the parameter is unused, and the underscore is
/// what keeps `noUnusedParameters` from refusing the emitted module.
fn parameter(expression: &str, name: &str) -> String {
    if reads(expression, name) {
        name.to_owned()
    } else {
        format!("_{name}")
    }
}

/// Whether `expression` reads the variable `name`, rather than a longer identifier containing it, a
/// property of that name, or a string spelling it.
fn reads(expression: &str, name: &str) -> bool {
    let identifier = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '$';
    expression.match_indices(name).any(|(start, _)| {
        let before = &expression[..start];
        let member = before.ends_with('.') && !before.ends_with("...");
        !member
            && !before
                .chars()
                .next_back()
                .is_some_and(|c| identifier(c) || c == '"')
            && !expression[start + name.len()..]
                .chars()
                .next()
                .is_some_and(|c| identifier(c) || c == '"')
    })
}

/// The encode/decode pair module for one transforming component, or `None` when the component
/// declares no twin.
///
/// One module per component, mirroring `types/components/`, so a component and its conversion are
/// one file apart and deleting a component removes both. The pairs are exported rather than inlined
/// at the call site because they double as the revive helpers for a cache-hydration boundary, which
/// is why each takes `path` with a default: called directly on a value the caller owns, the root is
/// the empty path.
fn emit_component_pairs(
    emitter: &Emitter<'_, '_>,
    index: usize,
    name: &str,
) -> Option<GeneratedFile> {
    let schema = &emitter.model.analyzed.ir.schemas[index];
    let file_base = emitter.model.component_files[index].clone()?;
    // Infallible: `allocate_paths` registers a component's file base and its target together, so a
    // component with a file base has a target.
    let target = emitter
        .model
        .schema_target(&schema.source.source_id, &schema.source.json_pointer)
        .expect("a component with an allocated file has a registered target");
    if !target.transforms {
        return None;
    }
    let mut type_imports: BTreeSet<String> = BTreeSet::new();
    // What this module binds, before anything is rendered: the conversion carries the codec name
    // into its expressions, so the import's local name has to be settled first.
    let mut declared: BTreeSet<String> = BTreeSet::new();
    for position in [
        TypePosition::Neutral,
        TypePosition::Request,
        TypePosition::Response,
    ] {
        let Some(wire) = target.wire_export(position) else {
            continue;
        };
        let application = target.variant_name(position);
        declared.insert(application.clone());
        declared.insert(wire.clone());
        type_imports.insert(application.clone());
        type_imports.insert(wire);
        let stem = if position == TypePosition::Neutral {
            name
        } else {
            application.as_str()
        };
        for direction in [Direction::Decode, Direction::Encode] {
            declared.insert(format!("{}{stem}", direction.prefix()));
        }
        if super::client::reaches_non_integer_transform(emitter.model, &schema.schema) {
            declared.insert(format!("encode{stem}NonJson"));
        }
        if emitter
            .model
            .transform_facts()
            .reaches_kind(&schema.schema, TransformKind::IntegerBigInt)
        {
            declared.insert(format!("revive{stem}"));
        }
    }
    // A sibling pair this module calls is bound here too, and its name is derived from a component
    // the document named — so `decodeInstant` can arrive from a sibling as readily as from the
    // kernel. Every component whose name a kernel codec ends in is enough to know that: seeding it
    // here is what makes the *kernel* import yield, leaving the sibling its own name.
    let module_imports = transform_module_imports();
    for allocated in &emitter.model.analyzed.schema_names {
        for direction in [Direction::Decode, Direction::Encode, Direction::Revive] {
            let pair = format!("{}{}", direction.prefix(), allocated.name);
            if module_imports.values().any(|names| names.contains(&pair)) {
                declared.insert(pair);
            }
        }
    }
    let (kernel, alias_diagnostics) =
        super::assign_import_aliases(&declared, &BTreeSet::new(), &module_imports, &schema.source);
    emitter
        .deferred_diagnostics
        .borrow_mut()
        .extend(alias_diagnostics);
    // A component module never renames a sibling codec, so unlike an operation module it renders
    // once. The two ways one could collide are both closed upstream: name allocation renames this
    // component's own position variant when another component already carries that name, and a
    // document declaring both `Instant` and `InstantBody` — the only pair that could reach a
    // kernel import's replacement name — is already fatal at OASTS4102.
    let aliases = ModuleAliases {
        kernel,
        siblings: HashMap::default(),
    };
    let RenderedPairs {
        bodies,
        pointers,
        helpers,
        pair_imports,
    } = render_component_pairs(emitter, index, name, &aliases);
    let mut content = emitter.header();
    let header_len = content.len();
    let extension = import_extension(emitter.model);
    let relative_path = format!(
        "{}/{TRANSFORM_SUBDIR}/components/{file_base}.ts",
        emitter.model.dirs.client
    );
    content.push_str(&format!(
        "import type {{ {} }} from {};\n",
        type_imports.into_iter().collect::<Vec<_>>().join(", "),
        super::render_ts_string(&relative_import(
            &relative_path,
            &[emitter.model.dirs.types, "components", &file_base],
            &extension,
        ))
    ));
    content.push_str(&format!(
        "import type {{ {} }} from \"../result{extension}\";\n",
        super::import_clause("ApplicationPath".to_owned(), &aliases.kernel)
    ));
    if !helpers.is_empty() {
        content.push_str(&format!(
            "import {{ {} }} from \"../runtime{extension}\";\n",
            helpers
                .into_iter()
                .map(|helper| super::import_clause(helper.to_owned(), &aliases.kernel))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    for (file, names) in pair_imports {
        if file == file_base {
            continue;
        }
        content.push_str(&format!(
            "import {{ {} }} from \"./{file}{extension}\";\n",
            names
                .into_iter()
                .map(|codec| super::import_clause(codec, &aliases.siblings))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    content.push('\n');
    write_pointer_constants(&mut content, &pointers, &bodies);
    content.push_str(&bodies);
    Some(GeneratedFile {
        relative_path,
        content: super::insert_temporal_reference(
            content,
            header_len,
            emitter.model.consumer_provides_temporal,
        ),
    })
}

/// Which module declares the payload pair one codec converts between.
enum PayloadModule {
    /// The types artifact's operation module, which names the status-wide response alias.
    Types,
    /// The client's own operation module, which names each discriminated entry's payload — the same
    /// place the request surface's `{Stem}Input` pair is declared.
    Client,
}

/// One emitted response decoder: the payload pair it converts between, the schema it converts, and
/// where that pair is declared.
struct ResponseCodec {
    application: String,
    schema: SchemaNode,
    source: SourceRef,
    declared_by: PayloadModule,
}

/// The decoders one operation emits, in the order the types module declares its responses.
///
/// The client decides *what* converts — this reads that answer rather than restating it, so the
/// codec this emits and the call the client emits cannot disagree about which branches convert or
/// what their payloads are named.
fn response_codecs(
    emitter: &Emitter<'_, '_>,
    plan: &OperationPlan,
    stem: &str,
) -> Vec<ResponseCodec> {
    let conversions = super::client::response_conversions(emitter.model, plan, stem);
    // Sorted by the alias the types module declares, which is the order that module writes its
    // responses in. Taken from the plan rather than joined against the types module's own list:
    // both render the same name from the same status, and reconciling two spellings by string
    // equality would drop a codec silently if either ever moved.
    let mut branches = plan
        .response_table
        .iter()
        .zip(&conversions)
        .map(|(response, conversion)| {
            (
                super::client::response_type_name(stem, response),
                response,
                conversion,
            )
        })
        .collect::<Vec<_>>();
    branches.sort_by(|left, right| left.0.cmp(&right.0));
    let mut codecs = Vec::new();
    for (application, response, conversion) in branches {
        match conversion {
            ResponseConversion::None => {}
            // The alias names the branch's whole payload, which is the one entry it declares — the
            // source stays the response's own, because that is the position the alias is declared
            // at and the pointer a failed decode reports.
            ResponseConversion::Whole(entry) => codecs.push(ResponseCodec {
                schema: response.media[*entry].schema.clone(),
                source: response.source.clone(),
                application,
                declared_by: PayloadModule::Types,
            }),
            // An event entry is no different here: its pair names the event, and the schema it
            // converts is the one the entry declares — which is the event's, because that is what
            // an SSE entry's schema describes.
            ResponseConversion::PerEntry(entries) => {
                for conversion in entries {
                    let entry = &response.media[conversion.index];
                    codecs.push(ResponseCodec {
                        application: conversion.name.clone(),
                        schema: entry.schema.clone(),
                        source: entry.source.clone(),
                        declared_by: PayloadModule::Client,
                    });
                }
            }
        }
    }
    // Each JSON part a buffered multipart response hands its hook converts on its own, its pair declared in the client module.
    codecs.extend(
        super::client::response_part_codecs(emitter.model, plan, stem)
            .into_iter()
            .map(|codec| ResponseCodec {
                application: codec.name,
                schema: codec.schema,
                source: codec.source.clone(),
                declared_by: PayloadModule::Client,
            }),
    );
    codecs
}

/// An operation's request codecs: the operation encoder where `whole` holds, and each part and item codec `request_slot_codecs` plans.
#[derive(Clone, Copy)]
struct RequestCodecs<'a, 'plan> {
    whole: bool,
    slots: &'a [super::client::SlotCodec<'plan>],
}

/// Renders one operation's codecs under `aliases`.
///
/// Split out because the module may have to be rendered twice: which siblings it calls is only
/// known once the walk has run, and the walk resolves those names through the aliases — so the pass
/// that discovers a collision is never the pass that can settle it.
fn render_operation_pairs(
    emitter: &Emitter<'_, '_>,
    operation: &Operation,
    plan: &OperationPlan,
    stem: &str,
    request: RequestCodecs<'_, '_>,
    responses: &[ResponseCodec],
    aliases: &ModuleAliases,
) -> RenderedPairs {
    let RequestCodecs {
        whole: request_transforms,
        slots: slot_codecs,
    } = request;
    let path_type = local_import_name("ApplicationPath", &aliases.kernel);
    let mut rendered = RenderedPairs::default();
    if request_transforms {
        let application = format!("{stem}Input");
        let wire = format!("{application}Wire");
        let schema = operation_input_schema(emitter, operation, plan);
        let mut builder = PairBuilder::new(emitter, TypePosition::Request, aliases);
        builder.non_json_roots = non_json_request_roots(emitter, plan);
        let converted = builder.convert(&schema, Direction::Encode, "value", "path", Frame::ROOT);
        rendered.pointers = builder.pointers;
        rendered.helpers = builder.helpers;
        rendered.pair_imports = builder.pair_imports;
        let body = guarded_body(
            converted,
            Direction::Encode,
            &mut rendered.pointers,
            &mut rendered.helpers,
            &operation.source,
        );
        rendered.bodies.push_str(&format!(
            "\nexport function encode{application}(value: {application}, path: {path_type} = []): {wire} {{\n  return {body};\n}}\n"
        ));
    }

    // Each part and item codec converts the value the runtime hands it just before `JSON.stringify` writes it, so every int64 leaf below it is a JSON boundary.
    for codec in slot_codecs {
        let application = &codec.name;
        let wire = format!("{application}Wire");
        let mut builder = PairBuilder::new(emitter, TypePosition::Request, aliases);
        builder.pointers = rendered.pointers;
        builder.helpers = rendered.helpers;
        builder.pair_imports = rendered.pair_imports;
        let converted = builder.convert(
            &codec.schema,
            Direction::Encode,
            "value",
            "path",
            Frame::ROOT,
        );
        rendered.pointers = builder.pointers;
        rendered.helpers = builder.helpers;
        rendered.pair_imports = builder.pair_imports;
        let body = guarded_body(
            converted,
            Direction::Encode,
            &mut rendered.pointers,
            &mut rendered.helpers,
            codec.source,
        );
        rendered.bodies.push_str(&format!(
            "\nexport function encode{application}(value: {application}, path: {path_type} = []): {wire} {{\n  return {body};\n}}\n"
        ));
    }

    for codec in responses {
        let application = &codec.application;
        let wire = format!("{application}Wire");
        let mut builder = PairBuilder::new(emitter, TypePosition::Response, aliases);
        builder.pointers = rendered.pointers;
        builder.helpers = rendered.helpers;
        builder.pair_imports = rendered.pair_imports;
        let converted = builder.convert(
            &codec.schema,
            Direction::Decode,
            "value",
            "path",
            Frame::ROOT,
        );
        rendered.pointers = builder.pointers;
        rendered.helpers = builder.helpers;
        rendered.pair_imports = builder.pair_imports;
        let body = guarded_body(
            converted,
            Direction::Decode,
            &mut rendered.pointers,
            &mut rendered.helpers,
            &codec.source,
        );
        rendered.bodies.push_str(&format!(
            "\nexport function decode{application}(value: {wire}, path: {path_type} = []): {application} {{\n  return {body};\n}}\n"
        ));
        if emitter
            .model
            .transform_facts()
            .reaches_kind(&codec.schema, TransformKind::IntegerBigInt)
        {
            let mut builder = PairBuilder::new(emitter, TypePosition::Response, aliases);
            builder.pointers = rendered.pointers;
            builder.helpers = rendered.helpers;
            builder.pair_imports = rendered.pair_imports;
            let expression = builder
                .convert(
                    &codec.schema,
                    Direction::Revive,
                    "value",
                    "path",
                    Frame::ROOT,
                )
                .unwrap_or("value".to_owned());
            builder.helpers.insert("withLosslessJson");
            rendered.pointers = builder.pointers;
            rendered.helpers = builder.helpers;
            rendered.pair_imports = builder.pair_imports;
            let with_lossless = local_import_name("withLosslessJson", &aliases.kernel);
            let parameter = revive_parameter(&expression);
            let body = guarded_body(
                Some(format!("{with_lossless}(lossless, () => ({expression}))")),
                Direction::Revive,
                &mut rendered.pointers,
                &mut rendered.helpers,
                &codec.source,
            );
            rendered.bodies.push_str(&format!(
                "\nexport function revive{application}({parameter}: {wire}, lossless: unknown, path: {path_type} = []): {wire} {{\n  return {body};\n}}\n"
            ));
        }
    }
    rendered
}

/// The request encoder and response decoders for one operation, or `None` when every position is
/// identity. Names and ordering mirror the operation types module exactly.
fn emit_operation_pairs(
    emitter: &Emitter<'_, '_>,
    operation: &Operation,
    plan: &OperationPlan,
    allocated_name: &str,
    file_base: &str,
) -> Option<GeneratedFile> {
    let stem = uppercase_first(allocated_name);
    let request_transforms = super::client::request_transform_binding(emitter.model, plan);
    let slot_codecs = super::client::request_slot_codecs(emitter.model, plan, &stem);
    let responses = response_codecs(emitter, plan, &stem);
    if !request_transforms && slot_codecs.is_empty() && responses.is_empty() {
        return None;
    }

    let mut type_imports = BTreeSet::new();
    // Payload names the client's own operation module declares: the request surface's pair, and
    // every per-entry response pair a discriminated branch narrows to.
    let mut client_imports = BTreeSet::new();
    for codec in &responses {
        let names = match codec.declared_by {
            PayloadModule::Types => &mut type_imports,
            PayloadModule::Client => &mut client_imports,
        };
        names.insert(codec.application.clone());
        names.insert(format!("{}Wire", codec.application));
    }
    for codec in &slot_codecs {
        client_imports.insert(codec.name.clone());
        client_imports.insert(format!("{}Wire", codec.name));
    }

    // Settled before anything renders, for the reason `emit_component_pairs` gives.
    let mut declared: BTreeSet<String> = BTreeSet::new();
    if request_transforms {
        declared.insert(format!("{stem}Input"));
        declared.insert(format!("{stem}InputWire"));
        declared.insert(format!("encode{stem}Input"));
    }
    for codec in &slot_codecs {
        declared.insert(codec.name.clone());
        declared.insert(format!("{}Wire", codec.name));
        declared.insert(format!("encode{}", codec.name));
    }
    for codec in &responses {
        declared.insert(codec.application.clone());
        declared.insert(format!("{}Wire", codec.application));
        declared.insert(format!("decode{}", codec.application));
        if emitter
            .model
            .transform_facts()
            .reaches_kind(&codec.schema, TransformKind::IntegerBigInt)
        {
            declared.insert(format!("revive{}", codec.application));
        }
    }
    let own_declared = declared.clone();
    let module_imports = transform_module_imports();
    for allocated in &emitter.model.analyzed.schema_names {
        for direction in [Direction::Decode, Direction::Encode, Direction::Revive] {
            let pair = format!("{}{}", direction.prefix(), allocated.name);
            if module_imports.values().any(|names| names.contains(&pair)) {
                declared.insert(pair);
            }
        }
    }
    // Rendered twice on a collision, for the reason `emit_component_pairs` gives. A component named
    // after one of this operation's response payloads is the shape that reaches it.
    let mut siblings: BTreeSet<String> = BTreeSet::new();
    let mut settled = false;
    let (aliases, rendered) = loop {
        let (kernel, alias_diagnostics) = super::assign_import_aliases(
            &declared,
            &BTreeSet::new(),
            &module_imports,
            &operation.source,
        );
        let kernel_locals = kernel_local_names(&module_imports, &kernel);
        let reserved: BTreeSet<&str> = kernel_locals.iter().map(String::as_str).collect();
        let (sibling_aliases, sibling_diagnostics) = super::assign_import_aliases(
            &own_declared,
            &reserved,
            &sibling_alias_imports(&siblings),
            &operation.source,
        );
        let aliases = ModuleAliases {
            kernel,
            siblings: sibling_aliases,
        };
        let rendered = render_operation_pairs(
            emitter,
            operation,
            plan,
            &stem,
            RequestCodecs {
                whole: request_transforms,
                slots: &slot_codecs,
            },
            &responses,
            &aliases,
        );
        let imported = sibling_import_names(&rendered.pair_imports);
        if !settled
            && imported
                .iter()
                .any(|name| own_declared.contains(name) || reserved.contains(name.as_str()))
        {
            settled = true;
            siblings = imported;
            continue;
        }
        emitter
            .deferred_diagnostics
            .borrow_mut()
            .extend(alias_diagnostics.into_iter().chain(sibling_diagnostics));
        break (aliases, rendered);
    };
    let RenderedPairs {
        bodies,
        pointers,
        helpers,
        pair_imports,
    } = rendered;

    let mut content = emitter.header();
    let header_len = content.len();
    let extension = import_extension(emitter.model);
    let relative_path = format!(
        "{}/{TRANSFORM_SUBDIR}/operations/{file_base}.ts",
        emitter.model.dirs.client
    );
    if !type_imports.is_empty() {
        content.push_str(&format!(
            "import type {{ {} }} from {};\n",
            type_imports.into_iter().collect::<Vec<_>>().join(", "),
            super::render_ts_string(&relative_import(
                &relative_path,
                &[emitter.model.dirs.types, "operations", file_base],
                &extension,
            ))
        ));
    }
    if request_transforms {
        client_imports.insert(format!("{stem}Input"));
        client_imports.insert(format!("{stem}InputWire"));
    }
    if !client_imports.is_empty() {
        content.push_str(&format!(
            "import type {{ {} }} from \"../../operations/{file_base}{extension}\";\n",
            client_imports.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }
    content.push_str(&format!(
        "import type {{ {} }} from \"../result{extension}\";\n",
        super::import_clause("ApplicationPath".to_owned(), &aliases.kernel)
    ));
    if !helpers.is_empty() {
        content.push_str(&format!(
            "import {{ {} }} from \"../runtime{extension}\";\n",
            helpers
                .into_iter()
                .map(|helper| super::import_clause(helper.to_owned(), &aliases.kernel))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    for (file, names) in pair_imports {
        content.push_str(&format!(
            "import {{ {} }} from \"../components/{file}{extension}\";\n",
            names
                .into_iter()
                .map(|codec| super::import_clause(codec, &aliases.siblings))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    content.push('\n');
    write_pointer_constants(&mut content, &pointers, &bodies);
    content.push_str(&bodies);
    Some(GeneratedFile {
        relative_path,
        content: super::insert_temporal_reference(
            content,
            header_len,
            emitter.model.consumer_provides_temporal,
        ),
    })
}

/// Which way one handler codec converts: a request value the handler decodes, or a response value it encodes before writing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HandlerCodecDirection {
    /// A JSON request body, item or part the kernel parsed: `decode{name}` and `revive{name}`, as the client decodes a response.
    Decode,
    /// A JSON response body, item, event data or part the resolver returned: `encode{name}`, as the client encodes a request.
    Encode,
}

/// One JSON value an MSW handler converts under the bigint integer representation, run in the handler's direction rather than the client's.
pub(crate) struct HandlerCodec<'plan> {
    /// The stem the codec exports are named from: `decode{name}`, `revive{name}` or `encode{name}`.
    pub(crate) name: String,
    pub(crate) schema: &'plan SchemaNode,
    /// Where a failed conversion points when no leaf names a position.
    pub(crate) source: &'plan SourceRef,
    pub(crate) direction: HandlerCodecDirection,
}

/// The handler-direction codec module of one MSW handler, at `relative_path`, and the aliasing diagnostics it raised.
///
/// The client's operation codecs run the other way, so a handler gets its own: each composes the client's component codecs for a `$ref` and converts an inline schema itself, and imports only `client/transform/`, whose kernel holds the lossless parse a revive reads.
/// The pair types are written inline in each signature from the types artifact, since the client's operation modules, which declare the client's own pairs, are not imported.
pub(crate) fn emit_handler_codecs(
    emitter: &Emitter<'_, '_>,
    codecs: &[HandlerCodec<'_>],
    relative_path: &str,
    source: &SourceRef,
) -> (GeneratedFile, Vec<Diagnostic>) {
    let position = |direction| match direction {
        HandlerCodecDirection::Decode => TypePosition::Request,
        HandlerCodecDirection::Encode => TypePosition::Response,
    };
    let mut type_imports = BTreeMap::new();
    for codec in codecs {
        for axis in [TypeAxis::Application, TypeAxis::Wire] {
            emitter.collect_operation_imports(
                codec.schema,
                position(codec.direction),
                axis,
                &mut type_imports,
            );
        }
    }
    // The component types this module imports bind names too, so a component named after a kernel import makes the kernel import yield.
    let mut own_declared: BTreeSet<String> = BTreeSet::new();
    for codec in codecs {
        match codec.direction {
            HandlerCodecDirection::Decode => {
                own_declared.insert(format!("decode{}", codec.name));
                own_declared.insert(format!("revive{}", codec.name));
            }
            HandlerCodecDirection::Encode => {
                own_declared.insert(format!("encode{}", codec.name));
            }
        }
    }
    let mut declared = own_declared.clone();
    declared.extend(type_imports.values().flatten().cloned());
    let module_imports = transform_module_imports();
    for allocated in &emitter.model.analyzed.schema_names {
        for direction in [Direction::Decode, Direction::Encode, Direction::Revive] {
            let pair = format!("{}{}", direction.prefix(), allocated.name);
            if module_imports.values().any(|names| names.contains(&pair)) {
                declared.insert(pair);
            }
        }
    }
    // Rendered twice on a collision, for the reason `emit_operation_pairs` gives.
    let mut siblings: BTreeSet<String> = BTreeSet::new();
    let mut settled = false;
    let (aliases, rendered, diagnostics) = loop {
        let (kernel, alias_diagnostics) =
            super::assign_import_aliases(&declared, &BTreeSet::new(), &module_imports, source);
        let kernel_locals = kernel_local_names(&module_imports, &kernel);
        let reserved: BTreeSet<&str> = kernel_locals.iter().map(String::as_str).collect();
        let (sibling_aliases, sibling_diagnostics) = super::assign_import_aliases(
            &own_declared,
            &reserved,
            &sibling_alias_imports(&siblings),
            source,
        );
        let aliases = ModuleAliases {
            kernel,
            siblings: sibling_aliases,
        };
        let rendered = render_handler_codecs(emitter, codecs, &aliases);
        let imported = sibling_import_names(&rendered.pair_imports);
        if !settled
            && imported
                .iter()
                .any(|name| own_declared.contains(name) || reserved.contains(name.as_str()))
        {
            settled = true;
            siblings = imported;
            continue;
        }
        break (
            aliases,
            rendered,
            alias_diagnostics
                .into_iter()
                .chain(sibling_diagnostics)
                .collect::<Vec<_>>(),
        );
    };
    let RenderedPairs {
        bodies,
        pointers,
        helpers,
        pair_imports,
    } = rendered;
    let model = emitter.model;
    let extension = import_extension(model);
    let mut content = emitter.header();
    let header_len = content.len();
    for (file, names) in type_imports {
        content.push_str(&format!(
            "import type {{ {} }} from {};\n",
            names.into_iter().collect::<Vec<_>>().join(", "),
            render_ts_string(&relative_import(
                relative_path,
                &[model.dirs.types, "components", &file],
                &extension,
            ))
        ));
    }
    content.push_str(&format!(
        "import type {{ {} }} from {};\n",
        super::import_clause("ApplicationPath".to_owned(), &aliases.kernel),
        render_ts_string(&relative_import(
            relative_path,
            &[model.dirs.client, TRANSFORM_SUBDIR, "result"],
            &extension,
        ))
    ));
    // Never empty: each codec is planned only where an int64 is reached, so every body converts through `guarded`.
    content.push_str(&format!(
        "import {{ {} }} from {};\n",
        helpers
            .into_iter()
            .map(|helper| super::import_clause(helper.to_owned(), &aliases.kernel))
            .collect::<Vec<_>>()
            .join(", "),
        render_ts_string(&relative_import(
            relative_path,
            &[model.dirs.client, TRANSFORM_SUBDIR, "runtime"],
            &extension,
        ))
    ));
    for (file, names) in pair_imports {
        content.push_str(&format!(
            "import {{ {} }} from {};\n",
            names
                .into_iter()
                .map(|codec| super::import_clause(codec, &aliases.siblings))
                .collect::<Vec<_>>()
                .join(", "),
            render_ts_string(&relative_import(
                relative_path,
                &[model.dirs.client, TRANSFORM_SUBDIR, "components", &file],
                &extension,
            ))
        ));
    }
    content.push('\n');
    write_pointer_constants(&mut content, &pointers, &bodies);
    content.push_str(&bodies);
    (
        GeneratedFile {
            relative_path: relative_path.to_owned(),
            content: super::insert_temporal_reference(
                content,
                header_len,
                model.consumer_provides_temporal,
            ),
        },
        diagnostics,
    )
}

/// A conversion whose codec expression does not type as its declared type, which refuses a handler rather than emit a codec module that fails to compile.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum UntypedHandlerConversion {
    /// A decode dispatches a union by kind through a converting object branch, whose fall-through value keeps the wire type intersected with `any[]`.
    ConvertingObjectUnion,
    /// A tuple converts an element while its prefix and rest items differ in type, and the rest it slices off types as the union of every element.
    MixedTuple,
}

impl UntypedHandlerConversion {
    pub(crate) fn reason(self) -> &'static str {
        match self {
            Self::ConvertingObjectUnion => {
                "the application type applies an int64 transform through a union whose object branch converts as well, and a handler's codec does not type the value such a union passes through unconverted"
            }
            Self::MixedTuple => {
                "the application type applies an int64 transform inside a tuple whose prefix and rest items differ in type, and a handler's codec does not type the rest it slices off the tuple"
            }
        }
    }
}

/// The first conversion a handler's codec for `schema` cannot type in `direction`; the walk is the codec's own, so it stops at a `$ref` exactly where the codec calls a component codec instead.
pub(crate) fn untyped_handler_conversion(
    emitter: &Emitter<'_, '_>,
    schema: &SchemaNode,
    direction: HandlerCodecDirection,
) -> Option<UntypedHandlerConversion> {
    let aliases = ModuleAliases {
        kernel: HashMap::default(),
        siblings: HashMap::default(),
    };
    let (position, direction) = match direction {
        HandlerCodecDirection::Decode => (TypePosition::Request, Direction::Decode),
        HandlerCodecDirection::Encode => (TypePosition::Response, Direction::Encode),
    };
    let mut builder = PairBuilder::new(emitter, position, &aliases);
    builder.checks_typing = true;
    builder.convert(schema, direction, "value", "path", Frame::ROOT);
    builder.untyped
}

/// Renders a handler's codecs under `aliases`, which `emit_handler_codecs` may have to settle in a second pass.
fn render_handler_codecs(
    emitter: &Emitter<'_, '_>,
    codecs: &[HandlerCodec<'_>],
    aliases: &ModuleAliases,
) -> RenderedPairs {
    let path_type = local_import_name("ApplicationPath", &aliases.kernel);
    let mut rendered = RenderedPairs::default();
    for codec in codecs {
        let position = match codec.direction {
            HandlerCodecDirection::Decode => TypePosition::Request,
            HandlerCodecDirection::Encode => TypePosition::Response,
        };
        let application = emitter.render_type(codec.schema, position, TypeAxis::Application, 0);
        let wire = emitter.render_type(codec.schema, position, TypeAxis::Wire, 0);
        let directions: &[Direction] = match codec.direction {
            HandlerCodecDirection::Decode => &[Direction::Decode, Direction::Revive],
            HandlerCodecDirection::Encode => &[Direction::Encode],
        };
        for &direction in directions {
            let mut builder = PairBuilder::new(emitter, position, aliases);
            builder.pointers = std::mem::take(&mut rendered.pointers);
            builder.helpers = std::mem::take(&mut rendered.helpers);
            builder.pair_imports = std::mem::take(&mut rendered.pair_imports);
            let converted = builder.convert(codec.schema, direction, "value", "path", Frame::ROOT);
            if direction == Direction::Revive {
                builder.helpers.insert("withLosslessJson");
            }
            rendered.pointers = builder.pointers;
            rendered.helpers = builder.helpers;
            rendered.pair_imports = builder.pair_imports;
            let name = &codec.name;
            let signature = match direction {
                Direction::Decode => {
                    let body = guarded_body(
                        converted,
                        direction,
                        &mut rendered.pointers,
                        &mut rendered.helpers,
                        codec.source,
                    );
                    format!(
                        "decode{name}(value: {wire}, path: {path_type} = []): {application} {{\n  return {body};\n}}"
                    )
                }
                Direction::Revive => {
                    let expression = converted.unwrap_or("value".to_owned());
                    let with_lossless = local_import_name("withLosslessJson", &aliases.kernel);
                    let parameter = revive_parameter(&expression);
                    let body = guarded_body(
                        Some(format!("{with_lossless}(lossless, () => ({expression}))")),
                        direction,
                        &mut rendered.pointers,
                        &mut rendered.helpers,
                        codec.source,
                    );
                    format!(
                        "revive{name}({parameter}: {wire}, lossless: unknown, path: {path_type} = []): {wire} {{\n  return {body};\n}}"
                    )
                }
                Direction::Encode => {
                    let body = guarded_body(
                        converted,
                        direction,
                        &mut rendered.pointers,
                        &mut rendered.helpers,
                        codec.source,
                    );
                    format!(
                        "encode{name}(value: {application}, path: {path_type} = []): {wire} {{\n  return {body};\n}}"
                    )
                }
            };
            rendered.bodies.push_str("\nexport function ");
            rendered.bodies.push_str(&signature);
            rendered.bodies.push('\n');
        }
    }
    rendered
}

/// The operation request surface represented as the object shape its client module emits.
fn operation_input_schema(
    emitter: &Emitter<'_, '_>,
    operation: &Operation,
    plan: &OperationPlan,
) -> SchemaNode {
    let mut properties = Vec::new();
    for group in super::PARAMETER_GROUPS {
        let group_name = super::parameter_group_name(group);
        let ParameterGroup::Location(location) = group else {
            if let Some(querystring) = plan.querystring_plan.as_ref().filter(|querystring| {
                super::client::querystring_transforms(emitter.model, querystring)
            }) {
                properties.push((
                    group_name.to_owned(),
                    querystring_schema(emitter, querystring),
                    operation_property(querystring.required),
                ));
            }
            continue;
        };
        let parameters = plan
            .param_plans
            .iter()
            .filter(|parameter| parameter.resolved.location == location)
            .collect::<Vec<_>>();
        if parameters.is_empty() {
            continue;
        }
        // One lookup per parameter: the group's own optionality is derived from the same answers
        // rather than re-scanning the operation's parameter list a second time.
        let resolved = parameters
            .into_iter()
            .map(|parameter| {
                // Client parameter plans retain the source identity of the operation parameter
                // from which the planner created them.
                let required = operation
                    .parameters
                    .iter()
                    .find(|candidate| candidate.source == parameter.source)
                    .expect("a client parameter plan originates from its operation")
                    .required;
                (parameter, required)
            })
            .collect::<Vec<_>>();
        let required = resolved.iter().any(|(_, required)| *required);
        let group_properties = resolved
            .into_iter()
            .filter(|(parameter, _)| super::client::parameter_transforms(emitter.model, parameter))
            .map(|(parameter, required)| {
                (
                    parameter.name.clone(),
                    parameter.schema.clone(),
                    operation_property(required),
                )
            })
            .collect::<Vec<_>>();
        if group_properties.is_empty() {
            continue;
        }
        properties.push((
            group_name.to_owned(),
            object_schema(group_properties, operation.source.clone()),
            operation_property(required),
        ));
    }
    if let Some(body_plan) = &plan.body_plan
        && super::client::request_body_transforms(emitter.model, Some(body_plan))
    {
        properties.push((
            "body".to_owned(),
            request_body_schema(emitter, body_plan, operation.source.clone()),
            operation_property(
                operation
                    .request_body
                    .as_ref()
                    .is_some_and(|body| body.required),
            ),
        ));
    }
    object_schema(properties, operation.source.clone())
}

/// The querystring value's rendered client shape: a form-urlencoded value is its planned fields, as a urlencoded body's is, and any other is its schema.
fn querystring_schema(emitter: &Emitter<'_, '_>, plan: &QuerystringPlan) -> SchemaNode {
    match &plan.encoding {
        QuerystringEncoding::FormUrlencoded { fields } => {
            form_fields_schema(emitter, fields, plan.source.clone())
        }
        QuerystringEncoding::Json
        | QuerystringEncoding::Text
        | QuerystringEncoding::CallerSerialized => plan.schema.clone(),
    }
}

/// Schema roots whose request codec converts date leaves for a non-JSON serializer. Integer leaves
/// below these roots remain bigint primitives: raw-JSON values belong only at JSON boundaries.
fn non_json_request_roots(emitter: &Emitter<'_, '_>, plan: &OperationPlan) -> Vec<SourceRef> {
    let mut roots = plan
        .param_plans
        .iter()
        .filter(|parameter| {
            super::client::parameter_transforms(emitter.model, parameter)
                && !super::client::parameter_encodes_int64(parameter)
        })
        .map(|parameter| parameter.schema.meta().source.clone())
        .collect::<Vec<_>>();
    // A form querystring's fields keep their integer leaves as a form body's do. A JSON value converts them, and a text value is a string with none.
    if let Some(QuerystringEncoding::FormUrlencoded { fields }) = plan
        .querystring_plan
        .as_ref()
        .map(|querystring| &querystring.encoding)
    {
        collect_non_json_field_roots(emitter, fields, &mut roots);
    }
    if let Some(body) = &plan.body_plan {
        collect_non_json_body_roots(emitter, body, &mut roots);
    }
    roots
}

fn collect_non_json_field_roots(
    emitter: &Emitter<'_, '_>,
    fields: &[FormFieldPlan],
    roots: &mut Vec<SourceRef>,
) {
    roots.extend(
        fields
            .iter()
            .filter(|field| {
                super::client::form_field_transforms(emitter.model, field)
                    && !super::client::form_field_encodes_int64(field)
            })
            .map(|field| field.schema.meta().source.clone()),
    );
}

fn collect_non_json_body_roots(
    emitter: &Emitter<'_, '_>,
    plan: &BodyPlan,
    roots: &mut Vec<SourceRef>,
) {
    match plan {
        BodyPlan::FormUrlencoded { fields, .. } | BodyPlan::Multipart { fields, .. } => {
            collect_non_json_field_roots(emitter, fields, roots);
        }
        BodyPlan::ContentTypeDiscriminated { arms, .. } => {
            for arm in arms {
                collect_non_json_body_roots(emitter, &arm.plan, roots);
            }
        }
        BodyPlan::Json { .. }
        | BodyPlan::TopLevelText { .. }
        | BodyPlan::TopLevelBinary { .. }
        | BodyPlan::PositionalMultipart { .. }
        | BodyPlan::MultipartSequence { .. }
        | BodyPlan::TopLevelStream { .. }
        | BodyPlan::Sequence { .. } => {}
    }
}

/// The request body's rendered client shape, restricted to body plans the encoder can bind.
fn request_body_schema(
    emitter: &Emitter<'_, '_>,
    plan: &BodyPlan,
    source: SourceRef,
) -> SchemaNode {
    match plan {
        BodyPlan::Json {
            schema: Some(schema),
            ..
        } => schema.clone(),
        BodyPlan::FormUrlencoded {
            fields,
            source: body_source,
            ..
        }
        | BodyPlan::Multipart {
            fields,
            source: body_source,
            ..
        } => form_fields_schema(emitter, fields, body_source.clone()),
        BodyPlan::Json { .. }
        | BodyPlan::TopLevelText { .. }
        | BodyPlan::TopLevelBinary { .. }
        | BodyPlan::PositionalMultipart { .. }
        | BodyPlan::MultipartSequence { .. }
        | BodyPlan::TopLevelStream { .. }
        | BodyPlan::Sequence { .. } => SchemaNode::Any {
            meta: operation_schema_meta(source),
        },
        BodyPlan::ContentTypeDiscriminated { arms, all_concrete } => SchemaNode::AnyOf {
            branches: arms
                .iter()
                .map(|arm| {
                    let arm_source = arm.source.clone();
                    object_schema(
                        vec![
                            (
                                "contentType".to_owned(),
                                string_schema(
                                    arm_source.clone(),
                                    all_concrete
                                        .then(|| serde_json::Value::String(arm.media.clone())),
                                ),
                                operation_property(true),
                            ),
                            (
                                "body".to_owned(),
                                request_body_schema(emitter, &arm.plan, arm_source.clone()),
                                operation_property(true),
                            ),
                        ],
                        arm_source,
                    )
                })
                .collect(),
            discriminator: all_concrete.then(|| {
                Box::new(Discriminator {
                    property_name: "contentType".to_owned(),
                    mapping: Vec::new(),
                    default_mapping: None,
                    parent_requires: false,
                    source: source.clone(),
                })
            }),
            meta: operation_schema_meta(source),
        },
    }
}

/// The converting form fields' rendered client shape, shared by a form body and a form querystring.
fn form_fields_schema(
    emitter: &Emitter<'_, '_>,
    fields: &[FormFieldPlan],
    source: SourceRef,
) -> SchemaNode {
    object_schema(
        fields
            .iter()
            .filter(|field| super::client::form_field_transforms(emitter.model, field))
            .map(|field| {
                let rendered = form_field_render_schema(emitter.model, field);
                (
                    field.name.clone(),
                    form_field_schema(field, rendered),
                    operation_property(field.required),
                )
            })
            .collect(),
        source,
    )
}

/// One form field's actual input shape. Content-selected values wrap their schema payload under
/// `body`, while binary uploads render as `Blob | File` and carry no date/time value to convert.
fn form_field_schema(field: &FormFieldPlan, rendered: FormFieldRenderSchema<'_>) -> SchemaNode {
    let Some(body_schema) = rendered.schema else {
        return SchemaNode::Any {
            meta: operation_schema_meta(field.source.clone()),
        };
    };
    if !field.wrapper.wrapped {
        return body_schema.clone();
    }
    let properties = vec![
        (
            "body".to_owned(),
            body_schema.clone(),
            operation_property(true),
        ),
        (
            "contentType".to_owned(),
            string_schema(field.source.clone(), None),
            operation_property(true),
        ),
    ];
    let wrapper = object_schema(properties, field.source.clone());
    if rendered.repeated {
        SchemaNode::Array {
            items: Box::new(wrapper),
            finite: None,
            meta: operation_schema_meta(field.source.clone()),
        }
    } else {
        wrapper
    }
}

fn string_schema(source: SourceRef, const_value: Option<serde_json::Value>) -> SchemaNode {
    SchemaNode::Primitive {
        ty: PrimitiveType::String,
        format: None,
        enum_values: None,
        const_value,
        meta: operation_schema_meta(source),
    }
}

fn object_schema(properties: Vec<(String, SchemaNode, PropMeta)>, source: SourceRef) -> SchemaNode {
    SchemaNode::Object {
        properties,
        additional_properties: AdditionalProperties::Allowed(None),
        dependent_required: Vec::new(),
        finite: None,
        extra_required: Vec::new(),
        meta: operation_schema_meta(source),
    }
}

fn operation_schema_meta(source: SourceRef) -> SchemaMeta {
    SchemaMeta {
        source,
        ..SchemaMeta::default()
    }
}

const fn operation_property(required: bool) -> PropMeta {
    PropMeta {
        required,
        read_only: false,
        write_only: false,
    }
}

/// One operation entry point's returned expression.
///
/// A position that converts nothing returns the value untouched — there is no conversion to fault,
/// so wrapping it would cost a closure and a guard per call for nothing. A converting one is wrapped
/// so a native fault from walking a wrong-shaped container becomes the same result arm a rejected
/// leaf produces; the wrap goes here, at the entry point, rather than at every node beneath it.
fn guarded_body(
    converted: Option<String>,
    direction: Direction,
    pointers: &mut Vec<SourceRef>,
    helpers: &mut BTreeSet<&'static str>,
    source: &SourceRef,
) -> String {
    let Some(expression) = converted else {
        return "value".to_owned();
    };
    helpers.insert("guarded");
    let pointer = pointer_constant(pointers, source);
    let label = match direction {
        Direction::Encode => "request",
        Direction::Decode | Direction::Revive => "response",
    };
    format!("guarded(() => ({expression}), \"{label}\", {pointer})")
}

/// Appends one source location and names the constant `write_pointer_constants` will emit for it.
///
/// Appended rather than deduplicated: the locations already in the list are the schema positions the
/// conversion reads, and an entry point's own location — an operation or a response declaration — is
/// never one of them, so a lookup would never hit.
fn pointer_constant(pointers: &mut Vec<SourceRef>, source: &SourceRef) -> String {
    pointers.push(source.clone());
    format!("P{}", pointers.len() - 1)
}

/// Hoists one `SourcePointer` per distinct schema location, in first-seen order.
///
/// Hoisted rather than inlined at each call: the same location is named by both directions of a
/// pair, so one constant halves the emitted bytes it would otherwise cost, and a stable order keeps
/// double generation byte-identical.
///
/// A location is skipped when `bodies` never names it. An `allOf` merge renders each branch's
/// conversion — allocating its pointer as a side effect — and then keeps only the merged one, so
/// the discarded branch would otherwise leave a constant nothing reads. Indices stay as allocated
/// so a skip never renumbers a pointer a body already names.
fn write_pointer_constants(content: &mut String, pointers: &[SourceRef], bodies: &str) {
    for (index, pointer) in pointers.iter().enumerate() {
        let name = format!("P{index}");
        if !super::reads_identifier(bodies, &name) {
            continue;
        }
        content.push_str(&format!(
            "const {name} = {{ logicalSourceId: {}, jsonPointer: {} }};\n",
            render_ts_string(&pointer.source_id),
            render_ts_string(pointer.display_pointer())
        ));
    }
}

// --- conversion expressions ------------------------------------------------------------------

/// Which way a conversion runs. Decode turns a wire value into an application value; encode is its
/// inverse. Both are pure and share untouched subtrees by reference — the walker only descends into
/// paths that reach a conversion, so an unconverted subtree is copied by the enclosing spread.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Direction {
    Decode,
    Encode,
    Revive,
}

impl Direction {
    const fn codec(self, kind: TransformKind) -> Option<&'static str> {
        match (self, kind) {
            (Self::Decode, TransformKind::DateTimeDate) => Some("decodeDateTimeDate"),
            (Self::Encode, TransformKind::DateTimeDate) => Some("encodeDateTimeDate"),
            (Self::Decode, TransformKind::DateTimeInstant) => Some("decodeInstant"),
            (Self::Encode, TransformKind::DateTimeInstant) => Some("encodeInstant"),
            (Self::Decode, TransformKind::DatePlainDate) => Some("decodePlainDate"),
            (Self::Encode, TransformKind::DatePlainDate) => Some("encodePlainDate"),
            (Self::Decode, TransformKind::IntegerBigInt) => Some("decodeInt64"),
            (Self::Encode, TransformKind::IntegerBigInt) => Some("encodeInt64"),
            (Self::Revive, _) => None,
        }
    }

    const fn prefix(self) -> &'static str {
        match self {
            Self::Decode => "decode",
            Self::Encode => "encode",
            Self::Revive => "revive",
        }
    }
}

/// One object conversion under construction: the whole-value conversions to spread as its base, the
/// property assignments over them, and the keys the base must shed first.
#[derive(Default)]
struct ObjectParts {
    /// A conversion replacing the whole value, when the schema is an open map rather than a set of
    /// declared properties. Mutually exclusive with `parts` by construction.
    whole: Option<String>,
    /// Conversions that rebuild the whole value — an `allOf` branch with no keys to contribute one
    /// at a time, such as a union. Each spreads every key back whether it converted it or not, so
    /// only the first can be trusted: a second reverts it.
    ///
    /// This is the reason object-shaped branches are inlined instead of landing here: a base whose
    /// type converts an *optional* property cannot compile — `...value` keeps its own `at?: string`
    /// beside the base's `at?: Date` and the spread unions them, which assigns to neither surface.
    /// Shedding the key would mean knowing which keys the base converts, and a union-typed base has
    /// no single key set to read, so `collect_whole_value_base_refusals` refuses that document
    /// instead. What reaches here is the rest: a base every one of whose converted properties is
    /// required, where the spread overrides rather than unions.
    bases: Vec<String>,
    /// Conversions that write only the keys they convert. They spread *after* every base, because a
    /// base rewrites keys it does not own and would otherwise revert them; these never do, so
    /// nothing they write can be reverted in turn.
    passes: Vec<String>,
    parts: Vec<String>,
    omitted: Vec<String>,
    /// Components already inlined into this merge. A reference graph that reaches one component by
    /// more than one path — two branches per level each naming the level below — would otherwise
    /// walk it once per path and double the work at every level, while the parts it contributes the
    /// second time are the ones `assigned` discards. Per merge rather than per builder, because a
    /// property's own object is a different merge and inlines on its own terms.
    expanded: BTreeSet<usize>,
    /// The part each property name already contributed. Two `allOf` branches may constrain the same
    /// property, and the merged type declares it once — so the object literal has to assign it once
    /// too, or TypeScript refuses the duplicate key outright.
    assigned: BTreeMap<String, AssignedPart>,
}

/// Where one property's part landed, and whether the branch that put it there required it.
///
/// Which of two branches writes a shared property is not arbitrary. A branch that requires it makes
/// the merged member required, and only the unconditional assignment satisfies that — the
/// conditional spread an optional branch emits yields `at?: Date` for a member declared `at: Date`.
/// So a required branch replaces an optional one's part rather than being dropped as a duplicate.
#[derive(Clone, Copy)]
struct AssignedPart {
    index: usize,
    required: bool,
}

impl ObjectParts {
    /// The object literal these parts build over `value`, or `None` when nothing converts and the
    /// caller can keep the value by reference.
    fn render(self, value: &str, frame: Frame) -> Option<String> {
        if let Some(whole) = self.whole {
            return Some(whole);
        }
        if self.parts.is_empty() && self.bases.is_empty() && self.passes.is_empty() {
            return None;
        }
        // Broken across lines rather than joined: a real schema converts several properties, and a
        // single-line object literal runs to hundreds of columns in generated output no formatter is
        // ever allowed to touch.
        let mut base = value.to_owned();
        for name in &self.omitted {
            base = format!("omit({base}, {})", render_ts_string(name));
        }
        let mut spreads = vec![format!("...{base}")];
        spreads.extend(self.bases.iter().map(|base| format!("...{base}")));
        spreads.extend(self.parts);
        let literal_frame = if self.passes.is_empty() {
            frame
        } else {
            frame.inner()
        };
        let inner = " ".repeat(literal_frame.indent + 2);
        let closing = " ".repeat(literal_frame.indent);
        let literal = format!(
            "{{\n{inner}{},\n{closing}}}",
            spreads.join(&format!(",\n{inner}"))
        );
        if self.passes.is_empty() {
            Some(literal)
        } else {
            let argument = " ".repeat(frame.indent + 2);
            let closing = " ".repeat(frame.indent);
            Some(format!(
                "Object.assign(\n{argument}{literal},\n{argument}{}\n{closing})",
                self.passes.join(&format!(",\n{argument}"))
            ))
        }
    }
}

/// The test that selects one pattern property's conversion for a key, or `None` when the pattern
/// renders no index signature — then the declared type promises nothing for those keys and there is
/// nothing for a conversion to deliver.
///
/// The three forms are the three the types emitter can express as a template-literal key, and each
/// maps to the string test that accepts exactly the keys that key type accepts. There is no regex
/// here for the same reason there is none in the emitted type: a pattern outside these forms has no
/// key type, so it never reaches this.
fn pattern_key_test(pattern: &PatternProperty, key: &str) -> Option<KeyTest> {
    match pattern.type_key.as_ref()? {
        PatternPropertyKey::All => Some(KeyTest::Every),
        PatternPropertyKey::Prefix(prefix) => Some(KeyTest::When(format!(
            "{key}.startsWith({})",
            render_ts_string(prefix)
        ))),
        PatternPropertyKey::Contains(infix) => Some(KeyTest::When(format!(
            "{key}.includes({})",
            render_ts_string(infix)
        ))),
    }
}

/// Which keys one index signature's conversion claims.
enum KeyTest {
    /// Every key, so its conversion needs no test and leaves none unconverted.
    Every,
    /// The keys the expression accepts.
    When(String),
}

/// The four things every part of one object conversion reads: which direction it converts, the
/// expression the value is read from, the expression its source path is built from, and its frame.
/// They are always the same four for every part of one object, so they travel as one.
#[derive(Clone, Copy)]
struct ObjectSite<'a> {
    direction: Direction,
    value: &'a str,
    path: &'a str,
    frame: Frame,
}

/// Where one conversion sits: the callback-variable depth, so a nested `.map` callback never shadows
/// its parent's binding, and the indent its object literals break at.
#[derive(Clone, Copy)]
struct Frame {
    depth: usize,
    indent: usize,
}

impl Frame {
    const ROOT: Self = Self {
        depth: 0,
        indent: 2,
    };

    /// A frame for a value reached through a new callback binding.
    const fn nested(self) -> Self {
        Self {
            depth: self.depth + 1,
            indent: self.indent + 2,
        }
    }

    /// A frame for a value reached without a new binding — one level deeper in the literal only.
    const fn inner(self) -> Self {
        Self {
            depth: self.depth,
            indent: self.indent + 2,
        }
    }
}

/// Builds one module's conversion expressions, collecting the imports and hoisted pointer constants
/// they need as it goes.
struct PairBuilder<'a, 'model, 'input> {
    emitter: &'a Emitter<'model, 'input>,
    position: TypePosition,
    aliases: &'a ModuleAliases,
    /// Hoisted `SourcePointer` constants in first-seen order, so the emitted bytes stay stable.
    pointers: Vec<SourceRef>,
    /// Sibling pair modules this file calls into, keyed by file base.
    pair_imports: BTreeMap<String, BTreeSet<String>>,
    /// The codec kernel exports actually called, so the runtime import names exactly those.
    helpers: BTreeSet<&'static str>,
    /// Component schemas whose properties are being inlined into an `allOf` merge along the active
    /// walk. A component whose branch points back at an ancestor would inline forever; that branch
    /// falls back to its own codec call, which is where the recursion belongs.
    inlining: Vec<usize>,
    /// Roots encoded for parameter or form-style serializers. These codecs still convert dates but
    /// preserve every int64 below the root as the bigint primitive those serializers accept.
    non_json_roots: Vec<SourceRef>,
    non_json_encode: bool,
    /// Component-scoped non-JSON encoders inline references so their date-only semantics propagate
    /// without creating a parallel recursive codec graph.
    inline_non_json_refs: bool,
    /// Whether the walk renders the types a tuple's conversion compares, which only a handler's typing check pays for.
    checks_typing: bool,
    /// The first conversion along the walk whose expression does not type as its declared type.
    untyped: Option<UntypedHandlerConversion>,
}

impl<'a, 'model, 'input> PairBuilder<'a, 'model, 'input> {
    fn new(
        emitter: &'a Emitter<'model, 'input>,
        position: TypePosition,
        aliases: &'a ModuleAliases,
    ) -> Self {
        Self {
            emitter,
            position,
            aliases,
            pointers: Vec::new(),
            pair_imports: BTreeMap::new(),
            helpers: BTreeSet::new(),
            inlining: Vec::new(),
            non_json_roots: Vec::new(),
            non_json_encode: false,
            inline_non_json_refs: false,
            checks_typing: false,
            untyped: None,
        }
    }

    fn facts(&self) -> &TransformFacts<'input> {
        self.emitter.model.transform_facts()
    }

    /// The hoisted constant naming this schema's location, allocated on first use.
    fn pointer(&mut self, source: &SourceRef) -> String {
        // A plain loop, not `position(..).unwrap_or_else(..)`: the closure never runs on the first
        // call, where the list is still empty, and llvm-cov scores a never-instantiated closure as
        // an uncovered line under a 100%-lines gate.
        for (index, held) in self.pointers.iter().enumerate() {
            if held.source_id == source.source_id && held.json_pointer == source.json_pointer {
                return format!("P{index}");
            }
        }
        self.pointers.push(source.clone());
        format!("P{}", self.pointers.len() - 1)
    }

    /// The conversion `value` needs at `path`, or `None` when nothing under it converts and the
    /// caller can keep the value by reference.
    fn convert(
        &mut self,
        node: &SchemaNode,
        direction: Direction,
        value: &str,
        path: &str,
        frame: Frame,
    ) -> Option<String> {
        let enters_non_json = direction == Direction::Encode
            && !self.non_json_encode
            && self
                .non_json_roots
                .iter()
                .any(|source| source == &node.meta().source);
        if enters_non_json {
            self.non_json_encode = true;
        }
        let inner = self.convert_inner(node, direction, value, path, frame);
        if enters_non_json {
            self.non_json_encode = false;
        }
        let inner = inner?;
        // A nullable node admits null in both surfaces, and no codec accepts it.
        if node.meta().nullable {
            return Some(format!("{value} === null ? null : {inner}"));
        }
        Some(inner)
    }

    fn convert_inner(
        &mut self,
        node: &SchemaNode,
        direction: Direction,
        value: &str,
        path: &str,
        frame: Frame,
    ) -> Option<String> {
        if let Some(kind) = self.facts().site(node) {
            if self.non_json_encode && kind == TransformKind::IntegerBigInt {
                return None;
            }
            if direction == Direction::Revive {
                if kind != TransformKind::IntegerBigInt {
                    return None;
                }
                self.helpers.insert("losslessInt64");
                let helper = local_import_name("losslessInt64", &self.aliases.kernel);
                return Some(format!("{helper}({path})"));
            }
            let pointer = self.pointer(&node.meta().source);
            // This branch handles only revive and encode; both have a codec for every transform.
            let codec = direction
                .codec(kind)
                .expect("decode and encode directions always have a transform codec");
            self.helpers.insert(codec);
            let local = local_import_name(codec, &self.aliases.kernel);
            return Some(format!("{local}({value}, {pointer}, {path})"));
        }
        match node {
            SchemaNode::Ref { target, .. } => {
                // A reference resolving to nothing and one resolving to a component that does not
                // convert are the same answer here: nothing to call, so the value rides the
                // enclosing spread untouched.
                let target = self
                    .emitter
                    .model
                    .schema_target(&target.source_id, &target.json_pointer)
                    .filter(|target| target.transforms)?;
                if self.non_json_encode {
                    let node = &self.emitter.model.analyzed.ir.schemas[target.index].schema;
                    if !super::client::reaches_non_integer_transform(self.emitter.model, node) {
                        return None;
                    }
                    if self.inline_non_json_refs {
                        if self.inlining.contains(&target.index) {
                            return None;
                        }
                        self.inlining.push(target.index);
                        let converted = self.convert(node, direction, value, path, frame);
                        self.inlining.pop();
                        return converted;
                    }
                    let name = format!("encode{}NonJson", target.variant_name(self.position));
                    self.pair_imports
                        .entry(target.file_base.clone())
                        .or_default()
                        .insert(name.clone());
                    let local = local_import_name(&name, &self.aliases.siblings);
                    return Some(format!("{local}({value}, {path})"));
                }
                if direction == Direction::Revive
                    && !self.facts().reaches_kind(
                        &self.emitter.model.analyzed.ir.schemas[target.index].schema,
                        TransformKind::IntegerBigInt,
                    )
                {
                    return None;
                }
                let name = format!(
                    "{}{}",
                    direction.prefix(),
                    target.variant_name(self.position)
                );
                self.pair_imports
                    .entry(target.file_base.clone())
                    .or_default()
                    .insert(name.clone());
                let local = local_import_name(&name, &self.aliases.siblings);
                Some(format!("{local}({value}, {path})"))
            }
            SchemaNode::Object {
                properties,
                additional_properties,
                meta,
                ..
            } => self.convert_object(
                properties,
                additional_properties,
                &meta.validation_applicators().pattern_properties,
                direction,
                value,
                path,
                frame,
            ),
            SchemaNode::Array { items, .. } => {
                let item = format!("item{}", frame.depth);
                let index = format!("index{}", frame.depth);
                let element = self.convert(
                    items,
                    direction,
                    &item,
                    &format!("pushPath({path}, {index})"),
                    frame.nested(),
                )?;
                self.helpers.insert("pushPath");
                Some(format!(
                    "{value}.map(({}, {index}) => {})",
                    parameter(&element, &item),
                    parenthesize_arrow_object(element)
                ))
            }
            SchemaNode::Tuple {
                prefix_items, rest, ..
            } => self.convert_tuple(prefix_items, rest, direction, value, path, frame),
            SchemaNode::AllOf { branches, .. } => {
                // A converting branch that admits no object makes the whole value a non-object, so there are no keys to merge and spreading its result would discard it: the value converts as that branch does.
                let converting = branches
                    .iter()
                    .filter(|branch| self.facts().reaches(branch))
                    .collect::<Vec<_>>();
                if let Some(branch) = converting
                    .iter()
                    .find(|branch| !self.facts().json_kinds(branch).contains(JsonKinds::OBJECT))
                {
                    return self.convert(branch, direction, value, path, frame);
                }
                // So does a lone converting branch where the branches together still admit a scalar or an array: the value may not be an object at all, and the branch's own codec already keeps every key when it is one.
                let admitted = branches.iter().fold(JsonKinds::ANY, |kinds, branch| {
                    kinds.intersect(self.facts().json_kinds(branch))
                });
                if let [branch] = converting[..]
                    && !JsonKinds::OBJECT.union(JsonKinds::NULL).contains(admitted)
                {
                    return self.convert(branch, direction, value, path, frame);
                }
                let mut object = ObjectParts::default();
                let declared = self.declared_names_across(branches);
                let site = ObjectSite {
                    direction,
                    value,
                    path,
                    frame,
                };
                self.collect_parts(branches, &declared, site, &mut object);
                object.render(value, frame)
            }
            SchemaNode::OneOf { .. } | SchemaNode::AnyOf { .. } => {
                self.convert_union(node, direction, value, path, frame)
            }
            SchemaNode::Primitive { .. }
            | SchemaNode::Finite { .. }
            | SchemaNode::Any { .. }
            | SchemaNode::Never { .. }
            | SchemaNode::Unknown { .. } => None,
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the three things an object declares about its keys, plus where the conversion sits"
    )]
    fn convert_object(
        &mut self,
        properties: &[(String, SchemaNode, PropMeta)],
        additional_properties: &AdditionalProperties,
        patterns: &[PatternProperty],
        direction: Direction,
        value: &str,
        path: &str,
        frame: Frame,
    ) -> Option<String> {
        let mut object = ObjectParts::default();
        let declared = self.declared_names(properties);
        let site = ObjectSite {
            direction,
            value,
            path,
            frame,
        };
        self.collect_object_parts(
            properties,
            additional_properties,
            patterns,
            &declared,
            site,
            &mut object,
        );
        object.render(value, frame)
    }

    /// The property names an object declares in the position being rendered, in declaration order.
    ///
    /// This is the key set an index signature does *not* cover: the emitted type gives each of these
    /// its own member, so each is converted by its own property conversion and the entries pass has
    /// to skip it. A property outside the position is not declared in the rendered type at all, so
    /// the index signature does cover it and it is not in this set.
    fn declared_names(&self, properties: &[(String, SchemaNode, PropMeta)]) -> Vec<String> {
        properties
            .iter()
            .filter(|(_, _, meta)| property_in_position(meta, self.position))
            .map(|(name, _, _)| name.clone())
            .collect()
    }

    /// Every name the branches of one `allOf` declare, so each branch's index signature skips the
    /// keys any other branch gave a member of its own. The merged type declares them all, and the
    /// conversions merge into one object literal, so the exclusion has to be the merged set.
    fn declared_names_across(&self, branches: &[SchemaNode]) -> Vec<String> {
        let mut names = Vec::new();
        self.collect_declared_names(branches, &mut BTreeSet::new(), &mut names);
        names
    }

    /// `declared_names_across`, carrying the ref targets already walked.
    ///
    /// Entered and never left, which both terminates a recursive schema and keeps a reference graph
    /// that reaches one target by several paths from being walked once per path — the names a
    /// second walk would find are the ones the first already collected. Same reason
    /// `ObjectParts::expanded` exists, on the same graphs.
    fn collect_declared_names(
        &self,
        branches: &[SchemaNode],
        walked: &mut BTreeSet<usize>,
        names: &mut Vec<String>,
    ) {
        for branch in branches {
            match branch {
                SchemaNode::AllOf {
                    branches: nested, ..
                } => self.collect_declared_names(nested, walked, names),
                SchemaNode::Object { properties, .. } => {
                    for name in self.declared_names(properties) {
                        if !names.contains(&name) {
                            names.push(name);
                        }
                    }
                }
                // A referenced branch's properties are members of the merged type just as an
                // inline branch's are, whether the conversion inlines the branch or calls its
                // codec — either way no index signature in the merge may claim those keys.
                SchemaNode::Ref { target, .. } => {
                    if let Some(resolved) = self
                        .emitter
                        .model
                        .schema_target(&target.source_id, &target.json_pointer)
                        .filter(|resolved| !walked.contains(&resolved.index))
                    {
                        let node = &self.emitter.model.analyzed.ir.schemas[resolved.index].schema;
                        walked.insert(resolved.index);
                        self.collect_declared_names(std::slice::from_ref(node), walked, names);
                    }
                }
                _ => continue,
            }
        }
    }

    /// Collects one `allOf` node's parts.
    ///
    /// The branches all describe the same value, so their conversions merge rather than chain:
    /// chaining would read each later branch's properties off an earlier branch's *result*,
    /// recomputing it once per property. Every branch contributes its properties, each read off the
    /// original value; a branch that is neither an object nor a reference to one converts the whole
    /// value instead and contributes that as a base to spread.
    fn collect_parts(
        &mut self,
        branches: &[SchemaNode],
        declared: &[String],
        site: ObjectSite<'_>,
        object: &mut ObjectParts,
    ) {
        let ObjectSite {
            direction,
            value,
            path,
            frame,
        } = site;
        for branch in branches {
            match branch {
                SchemaNode::AllOf {
                    branches: nested, ..
                } => {
                    self.collect_parts(nested, declared, site, object);
                }
                SchemaNode::Object {
                    properties,
                    additional_properties,
                    meta,
                    ..
                } => self.collect_object_parts(
                    properties,
                    additional_properties,
                    &meta.validation_applicators().pattern_properties,
                    declared,
                    site,
                    object,
                ),
                // A nullable branch is excluded: its conversion is a guard around the whole value,
                // which is not something the merge can take a key at a time.
                SchemaNode::Ref {
                    target: reference, ..
                } if !branch.meta().nullable
                    && self.collect_referenced_parts(reference, declared, site, object) => {}
                _ => {
                    if let Some(converted) = self.convert(branch, direction, value, path, frame) {
                        object.bases.push(converted);
                    }
                }
            }
        }
    }

    /// Collects one `$ref` branch by reading the schema it names, in place of calling that schema's
    /// codec. Returns whether it could — a branch this cannot inline falls through to the call.
    ///
    /// A codec call rebuilds the whole value: it spreads every key back, converted or not. Two of
    /// them in one merge revert each other, and even one is uncompilable where the component
    /// converts an *optional* property, because the spread of `{ at?: Date }` over `...value`'s own
    /// `at?: string` unions to `Date | string` and assigns to neither surface. Contributing the
    /// referenced properties the way an inline object branch does answers both: each key is written
    /// once, by the part that converts it, and `omit` sheds the wire key it replaces. It also
    /// matches the merged type, which the types emitter renders by inlining these same branches.
    ///
    /// The cost is the shared call — a referenced component's conversion is emitted again at each
    /// merge that names it. That is the price of a merge whose keys are each written once.
    fn collect_referenced_parts(
        &mut self,
        reference: &SchemaRef,
        declared: &[String],
        site: ObjectSite<'_>,
        object: &mut ObjectParts,
    ) -> bool {
        // Copied out rather than reborrowed: the walk below takes `&mut self`, and the schema it
        // reads outlives this builder either way.
        let emitter = self.emitter;
        let Some(target) = emitter
            .model
            .schema_target(&reference.source_id, &reference.json_pointer)
            .filter(|target| target.transforms)
        else {
            // A reference resolving to nothing and one resolving to a component that does not
            // convert are the same answer `convert` gives them: nothing to contribute either way.
            return false;
        };
        if self.inlining.contains(&target.index) {
            return false;
        }
        let node = &emitter.model.analyzed.ir.schemas[target.index].schema;
        if !matches!(node, SchemaNode::Object { .. } | SchemaNode::AllOf { .. }) {
            return false;
        }
        if !object.expanded.insert(target.index) {
            return true;
        }
        self.inlining.push(target.index);
        self.collect_parts(std::slice::from_ref(node), declared, site, object);
        self.inlining.pop();
        true
    }

    fn collect_object_parts(
        &mut self,
        properties: &[(String, SchemaNode, PropMeta)],
        additional_properties: &AdditionalProperties,
        patterns: &[PatternProperty],
        declared: &[String],
        site: ObjectSite<'_>,
        object: &mut ObjectParts,
    ) {
        let ObjectSite {
            direction,
            value,
            path,
            frame,
        } = site;
        for (name, schema, meta) in properties {
            if !property_in_position(meta, self.position) {
                continue;
            }
            let access = format!("{value}{}", property_access(name));
            let Some(converted) = self.convert(
                schema,
                direction,
                &access,
                &format!("pushPath({path}, {})", render_ts_string(name)),
                frame.inner(),
            ) else {
                continue;
            };
            // A duplicate only gets to write when it is the stricter of the two — see
            // `AssignedPart` for why requiredness decides that.
            let held = object.assigned.get(name).copied();
            if held.is_some_and(|held| held.required || !meta.required) {
                continue;
            }
            self.helpers.insert("pushPath");
            let key = render_literal_key(name);
            let part = if meta.required {
                format!("{key}: {converted}")
            } else {
                // The base spread has to lose the key first — see `omit` in the codec kernel for why
                // the simpler conditional spread does not typecheck, and why assigning `undefined`
                // instead is worse. Emitted as a conditional spread so an absent optional stays
                // absent rather than becoming present-with-undefined.
                object.omitted.push(name.clone());
                self.helpers.insert("omit");
                format!("...({access} === undefined ? {{}} : {{ {key}: {converted} }})")
            };
            // Replacing in place rather than appending keeps declaration order, which is what makes
            // the emitted bytes independent of which branch happened to write the property first.
            let index = match held {
                Some(held) => {
                    object.parts[held.index] = part;
                    held.index
                }
                None => {
                    object.parts.push(part);
                    object.parts.len() - 1
                }
            };
            object.assigned.insert(
                name.clone(),
                AssignedPart {
                    index,
                    required: meta.required,
                },
            );
        }
        let entry = format!("entry{}", frame.depth);
        let key = format!("key{}", frame.depth);
        let entry_path = format!("pushPath({path}, {key})");
        // The fallback every key that matches no pattern takes: the index signature's own
        // conversion, or the value unchanged when the object declares none that converts.
        let fallback = match additional_properties {
            AdditionalProperties::Allowed(Some(schema)) | AdditionalProperties::Schema(schema) => {
                self.convert(schema, direction, &entry, &entry_path, frame.nested())
            }
            _ => None,
        };
        // Each pattern's conversion is selected by testing the key the same way the emitted type's
        // template-literal key matches it, so a key the type says is a `Date` is a key this
        // converts. `collect_union_refusals` has already refused everything this cannot express.
        //
        // `covered` is the conversion a key takes when no test above it matched. It starts as the
        // index signature's, and a pattern that types every key becomes it — while it is `None` no
        // conversion covers an untested key, so the pass has to select the keys it does cover.
        let mut covered = fallback;
        let mut tests = Vec::new();
        let mut converted = None;
        for pattern in patterns.iter().rev() {
            let Some(test) = pattern_key_test(pattern, &key) else {
                continue;
            };
            let Some(matched) = self.convert(
                &pattern.schema,
                direction,
                &entry,
                &entry_path,
                frame.nested(),
            ) else {
                continue;
            };
            match test {
                KeyTest::Every => {
                    covered = Some(matched);
                    converted = None;
                    tests.clear();
                }
                KeyTest::When(test) => {
                    converted = Some(match converted.or_else(|| covered.clone()) {
                        // The pass visits only keys some test accepts, so the last one needs no
                        // test of its own.
                        None => matched,
                        Some(otherwise) => format!("{test} ? {matched} : {otherwise}"),
                    });
                    tests.push(test);
                }
            }
        }
        let covers_every_key = covered.is_some();
        let Some(converted) = converted.or(covered) else {
            return;
        };
        self.helpers.insert("pushPath");
        // Two selections, both narrowing the keys this pass writes. Declared members are excluded
        // because each is converted by its own part. Untested keys are excluded when nothing covers
        // them — a pass that wrote them back unconverted would undo the conversions of any other
        // pass over the same value, which is what an `allOf` of two index signatures produces.
        let mut selections = Vec::new();
        if !declared.is_empty() {
            let skipped = declared
                .iter()
                .map(|name| render_ts_string(name))
                .collect::<Vec<_>>()
                .join(", ");
            selections.push(format!("![{skipped}].includes({key})"));
        }
        if !covers_every_key {
            tests.reverse();
            selections.push(tests.join(" || "));
        }
        let selection = if selections.is_empty() {
            String::new()
        } else {
            format!(".filter(([{key}]) => {})", selections.join(" && "))
        };
        let binding = if reads(&converted, &entry) {
            format!("[{key}, {entry}]")
        } else {
            format!("[{key}]")
        };
        let pass = format!(
            "Object.fromEntries(Object.entries({value}){selection}.map(({binding}) => [{key}, {converted}] as const))"
        );
        // A pass that writes every key *is* the whole value and replaces it. Any other pass spreads
        // over the value instead: the keys it leaves alone keep the type the value already gave
        // them, which a replacement would widen to the union of converted and unconverted and no
        // index signature would accept.
        if selection.is_empty() {
            object.whole = Some(pass);
        } else {
            object.passes.push(pass);
        }
    }

    fn convert_tuple(
        &mut self,
        prefix_items: &[SchemaNode],
        rest: &TupleRest,
        direction: Direction,
        value: &str,
        path: &str,
        frame: Frame,
    ) -> Option<String> {
        let mut parts = Vec::new();
        let mut converted = false;
        for (index, item) in prefix_items.iter().enumerate() {
            let access = format!("{value}[{index}]");
            match self.convert(
                item,
                direction,
                &access,
                &format!("pushPath({path}, {index})"),
                frame.inner(),
            ) {
                Some(expression) => {
                    self.helpers.insert("pushPath");
                    converted = true;
                    parts.push(expression);
                }
                None => parts.push(access),
            }
        }
        if let TupleRest::Schema(schema) = rest {
            let item = format!("item{}", frame.depth);
            let index = format!("index{}", frame.depth);
            if let Some(element) = self.convert(
                schema,
                direction,
                &item,
                &format!("pushPath({path}, {index} + {})", prefix_items.len()),
                frame.nested(),
            ) {
                self.helpers.insert("pushPath");
                converted = true;
                parts.push(format!(
                    "...{value}.slice({}).map(({}, {index}) => {})",
                    prefix_items.len(),
                    parameter(&element, &item),
                    parenthesize_arrow_object(element)
                ));
            } else {
                parts.push(format!("...{value}.slice({})", prefix_items.len()));
            }
            if self.checks_typing
                && converted
                && prefix_items
                    .iter()
                    .any(|item| self.types_differ(item, schema))
            {
                self.untyped
                    .get_or_insert(UntypedHandlerConversion::MixedTuple);
            }
        }
        converted.then(|| format!("[{}]", parts.join(", ")))
    }

    /// Whether `left` and `right` render as different application or wire types in this position.
    fn types_differ(&self, left: &SchemaNode, right: &SchemaNode) -> bool {
        [TypeAxis::Application, TypeAxis::Wire]
            .into_iter()
            .any(|axis| {
                self.emitter.render_type(left, self.position, axis, 0)
                    != self.emitter.render_type(right, self.position, axis, 0)
            })
    }

    fn convert_union(
        &mut self,
        node: &SchemaNode,
        direction: Direction,
        value: &str,
        path: &str,
        frame: Frame,
    ) -> Option<String> {
        // `convert` dispatches here only from its `OneOf | AnyOf` match arm.
        let (branches, _) =
            union_parts(node).expect("convert_union is called only for oneOf and anyOf nodes");
        // The refusal walk has already reported an indistinguishable union, so the run fails; there
        // is nothing honest to emit for it, and identity is what keeps the emitter total.
        // `resolve_dispatch` returns `Some` for exactly the same two union variants.
        match resolve_dispatch(self.emitter, self.facts(), node)
            .expect("a oneOf or anyOf node always resolves to a dispatch")
        {
            Ok(ResolvedDispatch::Identity) | Err(_) => None,
            Ok(ResolvedDispatch::Shared) => self.convert(
                // `Shared` requires at least one converting branch; an empty union is `Identity`.
                branches
                    .first()
                    .expect("a shared union dispatch has at least one branch"),
                direction,
                value,
                path,
                frame,
            ),
            Ok(ResolvedDispatch::Kind(kinds)) => {
                if direction != Direction::Encode
                    && kinds
                        .iter()
                        .any(|branch| branch.converts && branch.kinds.contains(JsonKinds::OBJECT))
                {
                    self.untyped
                        .get_or_insert(UntypedHandlerConversion::ConvertingObjectUnion);
                }
                let arms = kinds
                    .iter()
                    .filter(|branch| branch.converts)
                    .map(|branch| {
                        let test = self.branch_test(
                            &branches[branch.index],
                            branch.kinds,
                            direction,
                            value,
                        );
                        (test, branch.index)
                    })
                    .collect::<Vec<_>>();
                self.dispatch_arms(
                    Arms {
                        arms,
                        fallback: None,
                    },
                    branches,
                    direction,
                    value,
                    path,
                    frame,
                )
            }
            Ok(ResolvedDispatch::Discriminator {
                property,
                tags,
                default,
            }) => {
                let access = format!("{value}{}", property_access(&property));
                let arms = tags
                    .iter()
                    .enumerate()
                    // The default branch is the fallback already, so an arm of its own is redundant.
                    .filter(|(index, _)| Some(*index) != default)
                    .filter_map(|(index, literals)| {
                        let test = literals
                            .iter()
                            .map(|tag| format!("{access} === {}", render_ts_value(tag)))
                            .collect::<Vec<_>>()
                            .join(" || ");
                        (!test.is_empty()).then_some((test, index))
                    })
                    .collect::<Vec<_>>();
                self.dispatch_arms(
                    Arms {
                        arms,
                        fallback: default,
                    },
                    branches,
                    direction,
                    value,
                    path,
                    frame,
                )
            }
        }
    }

    /// The test selecting one union branch, in the surface the direction is reading.
    ///
    /// Decoding reads the wire, where every branch is a JSON value and its declared kinds decide.
    /// Encoding reads the application surface, where a converted branch holds a `Date` or a
    /// `Temporal` object rather than the string the kind set describes — so a branch that converts
    /// at its root is tested for that runtime object instead.
    fn branch_test(
        &mut self,
        branch: &SchemaNode,
        kinds: JsonKinds,
        direction: Direction,
        value: &str,
    ) -> String {
        if direction == Direction::Encode
            && let Some(kind) = self.facts().site_through_refs(branch)
        {
            return self.application_test(kind, value);
        }
        let test = kind_test(kinds, value);
        // A branch that converts at its root through a nested union holds more than its JSON kinds name, and a value the kind test misses falls through unconverted: on the application surface the runtime object or `bigint` itself, and on the wire an int64 is a `bigint` where a lossless parse kept the digits, or a raw JSON value an encoder wrote.
        let sites = self.facts().root_sites(branch);
        match direction {
            Direction::Encode => sites.into_iter().fold(test, |test, kind| {
                format!("{test} || {}", self.application_test(kind, value))
            }),
            Direction::Decode if sites.contains(&TransformKind::IntegerBigInt) => {
                self.helpers.insert("isRawJsonValue");
                format!("{test} || typeof {value} === \"bigint\" || isRawJsonValue({value})")
            }
            // A revive walk reads a plain parse, whose int64 is always a `number`.
            Direction::Decode | Direction::Revive => test,
        }
    }

    /// The test selecting a value one codec produced, on the application surface.
    fn application_test(&mut self, kind: TransformKind, value: &str) -> String {
        match kind {
            TransformKind::DateTimeDate => format!("{value} instanceof Date"),
            TransformKind::DateTimeInstant => {
                self.helpers.insert("isInstant");
                format!("isInstant({value})")
            }
            TransformKind::DatePlainDate => {
                self.helpers.insert("isPlainDate");
                format!("isPlainDate({value})")
            }
            TransformKind::IntegerBigInt => format!("typeof {value} === \"bigint\""),
        }
    }

    /// Chains one ternary per converting branch, falling through to the value itself — or, with a `fallback` branch that converts, to that branch's conversion. A fallback makes every other arm significant, so a non-converting arm then stays as `test ? value` rather than letting its values reach the fallback. Emitted in declared branch order, so the bytes follow the document.
    fn dispatch_arms(
        &mut self,
        Arms { arms, fallback }: Arms,
        branches: &[SchemaNode],
        direction: Direction,
        value: &str,
        path: &str,
        frame: Frame,
    ) -> Option<String> {
        let tail = fallback
            .and_then(|index| branches.get(index))
            .and_then(|branch| self.convert(branch, direction, value, path, frame));
        let mut rendered = Vec::new();
        for (test, index) in arms {
            // Dispatch arms are built by enumerating this exact branch slice.
            let branch = branches
                .get(index)
                .expect("a dispatch arm index originates from this union's branches");
            match self.convert(branch, direction, value, path, frame) {
                Some(expression) => rendered.push(format!("{test} ? {expression}")),
                None if tail.is_some() => rendered.push(format!("{test} ? {value}")),
                None => {}
            }
        }
        match tail {
            Some(tail) => {
                rendered.push(tail);
                Some(rendered.join(" : "))
            }
            None if rendered.is_empty() => None,
            None => Some(format!("{} : {value}", rendered.join(" : "))),
        }
    }
}

/// The ternary arms of one union dispatch, as `(test, branch index)` in emission order, and the branch converting whatever no arm selects.
struct Arms {
    arms: Vec<(String, usize)>,
    fallback: Option<usize>,
}

fn parenthesize_arrow_object(expression: String) -> String {
    if expression.starts_with('{') {
        format!("({expression})")
    } else {
        expression
    }
}

/// A JavaScript test selecting exactly the JSON value kinds in `kinds`.
fn kind_test(kinds: JsonKinds, value: &str) -> String {
    let mut tests = Vec::new();
    if kinds.contains(JsonKinds::NULL) {
        tests.push(format!("{value} === null"));
    }
    for (kind, name) in [
        (JsonKinds::BOOLEAN, "boolean"),
        (JsonKinds::NUMBER, "number"),
        (JsonKinds::STRING, "string"),
    ] {
        if kinds.contains(kind) {
            tests.push(format!("typeof {value} === {name:?}"));
        }
    }
    if kinds.contains(JsonKinds::ARRAY) {
        tests.push(format!("Array.isArray({value})"));
    }
    if kinds.contains(JsonKinds::OBJECT) {
        // Ordered so the cheap rejections run first, and `Array.isArray` last: an array is also
        // `typeof "object"`, so without it an array would select the object branch.
        tests.push(format!(
            "(typeof {value} === \"object\" && {value} !== null && !Array.isArray({value}))"
        ));
    }
    tests.join(" || ")
}

/// Property access that stays valid for a key needing quoting. Reads the same key renderer the
/// declarations read, so an access and the property it reaches can never disagree about quoting.
fn property_access(name: &str) -> String {
    let key = render_property_key(name);
    if key == name {
        format!(".{name}")
    } else {
        format!("[{key}]")
    }
}

#[cfg(test)]
mod tests {
    use crate::inputs::InputRecorder;
    use std::fs;

    use serde_json::{Value, json};
    use tempfile::TempDir;

    use super::*;
    use crate::client_model::{
        FieldSerializationPlan, FieldWrapperPlan, PartMediaPlan, PayloadKind, build_client_model,
    };
    use crate::config::{DateRepresentation, DateTimeRepresentation, ResolvedConfig, load_single};
    use crate::diag::DiagnosticSink;
    use crate::emit::emit_artifacts;
    use crate::loader::load_graph;
    use crate::parse::parse;
    use crate::semantic::analyze;

    /// The asset's only relative import, a sibling in the repo and a sibling once emitted — the
    /// generated re-export is what makes the emitted side true.
    const ASSET_RESULT_IMPORT: &str = "from \"./result.ts\"";

    /// Compiles `document` with the client enabled and `patch` applied to the resolved config,
    /// returning the emitted files and every diagnostic. Unlike `compile`, a failing run is expected.
    pub(super) fn compile_document(
        document: Value,
        patch: fn(&mut ResolvedConfig),
    ) -> (Vec<GeneratedFile>, Vec<Diagnostic>, bool) {
        let temp = TempDir::new().expect("temp directory");
        let input = temp.path().join("openapi.json");
        let config_path = temp.path().join("oasts.json");
        fs::write(
            &input,
            serde_json::to_vec(&document).expect("document JSON"),
        )
        .expect("write document");
        fs::write(
            &config_path,
            serde_json::to_vec(&json!({
                "schemaVersion": 1,
                "input": { "path": "./openapi.json" },
                "output": "./generated",
                "artifacts": { "types": true, "client": true },
                "client": {},
                "validation": { "engine": "off", "unchecked": "allow" }
            }))
            .expect("config JSON"),
        )
        .expect("write config");
        let mut resolved = load_single(Some(&config_path), temp.path()).expect("config resolves");
        patch(&mut resolved);
        let mut sink = DiagnosticSink::new();
        let graph =
            load_graph(&resolved, &mut InputRecorder::off(), &mut sink).expect("graph loads");
        let ir = parse(&graph, &mut sink).expect("input parses");
        let analyzed = analyze(ir, &resolved, &mut sink);
        let client = build_client_model(&analyzed, &resolved, &mut sink);
        let files = emit_artifacts(
            &analyzed,
            &resolved,
            &graph.source_tuples(),
            Some(&client),
            &mut InputRecorder::off(),
            &mut sink,
        );
        let has_errors = sink.has_errors();
        (files, sink.into_sorted_vec(), has_errors)
    }

    /// A document whose one operation returns `Notice`, plus whatever schemas it is given.
    /// A document that reads `Notice` back and also sends it. Both positions are occupied on
    /// purpose: a request/response twin is emitted only for a position the document actually uses,
    /// so a response-only document would leave every request-position assertion below with nothing
    /// to find — and would be asserting the absence of a twin rather than the shape of one.
    pub(super) fn notice_document(schemas: Value) -> Value {
        json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/notices": {
                    "get": {
                        "operationId": "listNotices",
                        "responses": {
                            "200": {
                                "description": "ok",
                                "content": {
                                    "application/json": {
                                        "schema": { "$ref": "#/components/schemas/Notice" }
                                    }
                                }
                            }
                        }
                    },
                    "post": {
                        "operationId": "createNotice",
                        "requestBody": {
                            "content": {
                                "application/json": {
                                    "schema": { "$ref": "#/components/schemas/Notice" }
                                }
                            }
                        },
                        "responses": { "204": { "description": "created" } }
                    }
                }
            },
            "components": { "schemas": schemas }
        })
    }

    fn refusals(diagnostics: &[Diagnostic]) -> Vec<&Diagnostic> {
        diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == "OASTS4301")
            .collect()
    }

    /// The branches of a kind dispatch, or `None` for any other resolution. Total rather than
    /// panicking, so no arm is left permanently uncovered; both answers are asserted below.
    fn kind_branches(
        dispatch: Option<&Result<ResolvedDispatch, Diagnostic>>,
    ) -> Option<&[KindBranch]> {
        match dispatch {
            Some(Ok(ResolvedDispatch::Kind(branches))) => Some(branches),
            _ => None,
        }
    }

    /// The dispatch a named component root resolves to, read the way Phase-4 rendering will read it.
    /// The refusal walk only ever keeps the `Err` arm, so this is the only way to observe the rest.
    fn resolved(
        document: Value,
        name: &str,
        patch: fn(&mut ResolvedConfig),
    ) -> Option<Result<ResolvedDispatch, Diagnostic>> {
        let temp = TempDir::new().expect("temp directory");
        let input = temp.path().join("openapi.json");
        let config_path = temp.path().join("oasts.json");
        fs::write(
            &input,
            serde_json::to_vec(&document).expect("document JSON"),
        )
        .expect("write document");
        fs::write(
            &config_path,
            serde_json::to_vec(&json!({
                "schemaVersion": 1,
                "input": { "path": "./openapi.json" },
                "output": "./generated"
            }))
            .expect("config JSON"),
        )
        .expect("write config");
        let mut resolved = load_single(Some(&config_path), temp.path()).expect("config resolves");
        patch(&mut resolved);
        let mut sink = DiagnosticSink::new();
        let graph =
            load_graph(&resolved, &mut InputRecorder::off(), &mut sink).expect("graph loads");
        let ir = parse(&graph, &mut sink).expect("input parses");
        let analyzed = analyze(ir, &resolved, &mut sink);
        let facts = TransformFacts::compute(&analyzed.ir, &resolved);
        let mut registrar = Registrar::new(&mut sink);
        let model = EmissionModel::new(&analyzed, &resolved, "digest".to_owned(), &mut registrar);
        let emitter = Emitter::new(&model);
        let node = &analyzed
            .ir
            .schemas
            .iter()
            .find(|schema| schema.name == name)
            .expect("declared component")
            .schema;
        resolve_dispatch(&emitter, &facts, node)
    }

    #[test]
    fn a_non_union_node_resolves_to_no_dispatch() {
        assert!(
            resolved(
                notice_document(json!({
                    "Notice": {
                        "type": "object",
                        "properties": { "at": { "type": "string", "format": "date-time" } }
                    }
                })),
                "Notice",
                |config| config.types.date_time = DateTimeRepresentation::Date,
            )
            .is_none()
        );
    }

    #[test]
    fn a_binary_upload_form_field_uses_an_untyped_transform_shape() {
        let source = SourceRef::default();
        let schema = form_field_schema(
            &FormFieldPlan {
                name: "archive".to_owned(),
                required: true,
                schema: SchemaNode::Primitive {
                    ty: PrimitiveType::String,
                    format: Some("binary".to_owned()),
                    enum_values: None,
                    const_value: None,
                    meta: SchemaMeta::default(),
                },
                serialization: FieldSerializationPlan::Content {
                    media: PartMediaPlan {
                        values: vec!["application/octet-stream".to_owned()],
                        payloads: vec![PayloadKind::Binary],
                        all_concrete: true,
                        binary_upload: true,
                        declared: false,
                        caller_boundary: Vec::new(),
                    },
                    encoding_source: None,
                    json_aliases: Vec::new(),
                    text_arms: crate::client_model::TextArmValue::Schema,
                },
                wrapper: FieldWrapperPlan {
                    wrapped: false,
                    content_type_literal: true,
                    filename: true,
                },
                position: crate::client_model::PartPosition::ByName,
                nested: None,
                value_type: crate::client_model::PartValueType::Schema,
                scalar: None,
                scalar_literals: Vec::new(),
                decoded: crate::client_model::PartDecodedType::Schema,
                source: source.clone(),
            },
            FormFieldRenderSchema {
                schema: None,
                repeated: false,
            },
        );
        assert_eq!(
            schema,
            SchemaNode::Any {
                meta: operation_schema_meta(source)
            }
        );
    }

    #[test]
    fn a_union_where_nothing_converts_resolves_to_identity() {
        // Also the negative side of `kind_branches`: an Identity resolution is not a kind dispatch.
        let dispatch = resolved(
            notice_document(json!({
                "Notice": { "oneOf": [{ "type": "string" }, { "type": "integer" }] }
            })),
            "Notice",
            |config| config.types.date_time = DateTimeRepresentation::Date,
        );
        assert_eq!(dispatch, Some(Ok(ResolvedDispatch::Identity)));
        assert!(kind_branches(dispatch.as_ref()).is_none());
    }

    #[test]
    fn a_nullable_converting_branch_resolves_to_a_kind_dispatch() {
        let dispatch = resolved(
            notice_document(json!({
                "Timed": {
                    "type": "object",
                    "properties": { "at": { "type": "string", "format": "date-time" } }
                },
                "Notice": {
                    "anyOf": [{ "$ref": "#/components/schemas/Timed" }, { "type": "null" }]
                }
            })),
            "Notice",
            |config| config.types.date_time = DateTimeRepresentation::Date,
        );
        let branches = kind_branches(dispatch.as_ref()).expect("kind dispatch");
        assert!(branches[0].converts);
        assert!(!branches[1].converts);
    }

    #[test]
    fn branches_converting_identically_resolve_to_one_shared_conversion() {
        let dispatch = resolved(
            notice_document(json!({
                "Notice": {
                    "oneOf": [
                        {
                            "type": "object",
                            "properties": {
                                "at": { "type": "string", "format": "date-time" },
                                "left": { "type": "string" }
                            }
                        },
                        {
                            "type": "object",
                            "properties": {
                                "at": { "type": "string", "format": "date-time" },
                                "right": { "type": "integer" }
                            }
                        }
                    ]
                }
            })),
            "Notice",
            |config| config.types.date_time = DateTimeRepresentation::Date,
        );
        assert_eq!(dispatch, Some(Ok(ResolvedDispatch::Shared)));
    }

    #[test]
    fn a_union_in_a_request_parameter_is_refused() {
        let mut document = notice_document(json!({
            "Notice": {
                "type": "object",
                "properties": { "at": { "type": "string", "format": "date-time" } }
            }
        }));
        document["paths"]["/notices"]["get"]["parameters"] = json!([{
            "name": "window",
            "in": "query",
            "schema": {
                "oneOf": [
                    {
                        "type": "object",
                        "properties": { "at": { "type": "string", "format": "date-time" } }
                    },
                    {
                        "type": "object",
                        "properties": { "on": { "type": "string", "format": "date-time" } }
                    }
                ]
            }
        }]);
        let (_files, diagnostics, _has_errors) = compile_document(document, |config| {
            config.types.date_time = DateTimeRepresentation::Date;
        });
        let flagged = refusals(&diagnostics);
        assert_eq!(flagged.len(), 1, "{diagnostics:#?}");
        assert_eq!(
            flagged[0].json_pointer.as_deref(),
            Some("/paths/~1notices/get/parameters/0/schema")
        );
    }

    #[test]
    fn a_discriminator_dispatches_branches_no_kind_separates() {
        let (_files, diagnostics, _has_errors) = compile_document(
            notice_document(json!({
                "Reminder": {
                    "type": "object",
                    "required": ["kind"],
                    "properties": {
                        "kind": { "type": "string", "const": "reminder" },
                        "at": { "type": "string", "format": "date-time" }
                    }
                },
                "Digest": {
                    "type": "object",
                    "required": ["kind"],
                    "properties": {
                        "kind": { "type": "string", "const": "digest" },
                        "on": { "type": "string", "format": "date" }
                    }
                },
                "Notice": {
                    "oneOf": [
                        { "$ref": "#/components/schemas/Reminder" },
                        { "$ref": "#/components/schemas/Digest" }
                    ],
                    "discriminator": { "propertyName": "kind" }
                }
            })),
            |config| {
                config.types.date_time = DateTimeRepresentation::Temporal;
                config.types.date = DateRepresentation::Temporal;
            },
        );
        assert!(
            refusals(&diagnostics).is_empty(),
            "the discriminator resolves both branches: {diagnostics:#?}"
        );
    }

    #[test]
    fn a_union_differing_only_in_requiredness_names_that_as_the_difference() {
        // The generic message points at conversions that are in fact identical, which sends the
        // reader looking for a difference that is not there.
        let (_files, diagnostics, _has_errors) = compile_document(
            notice_document(json!({
                "Notice": {
                    "anyOf": [
                        {
                            "type": "object",
                            "required": ["at"],
                            "properties": { "at": { "type": "string", "format": "date-time" } }
                        },
                        {
                            "type": "object",
                            "properties": { "at": { "type": "string", "format": "date-time" } }
                        }
                    ]
                }
            })),
            |config| config.types.date_time = DateTimeRepresentation::Date,
        );

        let refused = refusals(&diagnostics);
        assert_eq!(refused.len(), 1, "{diagnostics:#?}");
        assert!(
            refused[0]
                .message
                .contains("disagree on which of those properties they require"),
            "{refused:#?}"
        );
    }

    #[test]
    fn a_base_requiring_the_tag_proves_it_for_the_subtype_that_fixes_it() {
        // The standard spelling: the base requires `kind` as a plain string, and each subtype fixes
        // its literal without repeating `required`. The two facts live in different constituents of
        // the same `allOf`, and demanding both from one of them refused the whole pattern.
        let (_files, diagnostics, has_errors) = compile_document(
            notice_document(json!({
                "Base": {
                    "type": "object",
                    "required": ["kind"],
                    "properties": { "kind": { "type": "string" } }
                },
                "Reminder": {
                    "allOf": [
                        { "$ref": "#/components/schemas/Base" },
                        {
                            "type": "object",
                            "properties": {
                                "kind": { "const": "reminder" },
                                "at": { "type": "string", "format": "date-time" }
                            }
                        }
                    ]
                },
                "Digest": {
                    "allOf": [
                        { "$ref": "#/components/schemas/Base" },
                        {
                            "type": "object",
                            "properties": {
                                "kind": { "const": "digest" },
                                "on": { "type": "string", "format": "date-time" }
                            }
                        }
                    ]
                },
                "Notice": {
                    "oneOf": [
                        { "$ref": "#/components/schemas/Reminder" },
                        { "$ref": "#/components/schemas/Digest" }
                    ],
                    "discriminator": { "propertyName": "kind" }
                }
            })),
            |config| config.types.date_time = DateTimeRepresentation::Date,
        );

        assert!(!has_errors, "{diagnostics:#?}");
        assert!(refusals(&diagnostics).is_empty(), "{diagnostics:#?}");
    }

    #[test]
    fn a_discriminator_whose_tag_is_optional_does_not_dispatch() {
        // Dispatched on it before this. `value.kind === "reminder"` does not narrow an optional
        // property, so both arms were type errors, and a payload omitting the tag fell through
        // every arm unconverted.
        let (_files, diagnostics, _has_errors) = compile_document(
            notice_document(json!({
                "Reminder": {
                    "type": "object",
                    "properties": {
                        "kind": { "type": "string", "const": "reminder" },
                        "at": { "type": "string", "format": "date-time" }
                    }
                },
                "Digest": {
                    "type": "object",
                    "required": ["kind"],
                    "properties": {
                        "kind": { "type": "string", "const": "digest" },
                        "on": { "type": "string", "format": "date" }
                    }
                },
                "Notice": {
                    "oneOf": [
                        { "$ref": "#/components/schemas/Reminder" },
                        { "$ref": "#/components/schemas/Digest" }
                    ],
                    "discriminator": { "propertyName": "kind" }
                }
            })),
            |config| {
                config.types.date_time = DateTimeRepresentation::Temporal;
                config.types.date = DateRepresentation::Temporal;
            },
        );

        let refused = refusals(&diagnostics);
        assert_eq!(refused.len(), 1, "{diagnostics:#?}");
        assert!(
            refused[0].message.contains("requires and fixes"),
            "{refused:#?}"
        );
    }

    #[test]
    fn branches_no_kind_and_no_discriminator_separate_are_refused() {
        let (_files, diagnostics, _has_errors) = compile_document(
            notice_document(json!({
                "Notice": {
                    "oneOf": [
                        {
                            "type": "object",
                            "properties": { "at": { "type": "string", "format": "date-time" } }
                        },
                        {
                            "type": "object",
                            "properties": { "on": { "type": "string", "format": "date-time" } }
                        }
                    ]
                }
            })),
            |config| config.types.date_time = DateTimeRepresentation::Date,
        );
        let flagged = refusals(&diagnostics);
        assert_eq!(flagged.len(), 1, "{diagnostics:#?}");
        assert!(flagged[0].message.contains("branches 0 and 1"));
        assert!(flagged[0].message.contains("declare a discriminator"));
        assert!(
            flagged[0]
                .message
                .contains("set the representation back to string")
        );
        assert_eq!(
            flagged[0].json_pointer.as_deref(),
            Some("/components/schemas/Notice")
        );
    }

    #[test]
    fn a_discriminator_whose_branches_prove_no_literal_does_not_rescue_the_union() {
        // Inline object branches carry no reference identity and fix no tag value, so nothing proves
        // a literal — a declared discriminator is not taken on trust.
        let (_files, diagnostics, _has_errors) = compile_document(
            notice_document(json!({
                "Notice": {
                    "oneOf": [
                        {
                            "type": "object",
                            "properties": {
                                "kind": { "type": "string" },
                                "at": { "type": "string", "format": "date-time" }
                            }
                        },
                        {
                            "type": "object",
                            "properties": {
                                "kind": { "type": "string" },
                                "on": { "type": "string", "format": "date-time" }
                            }
                        }
                    ],
                    "discriminator": { "propertyName": "kind" }
                }
            })),
            |config| config.types.date_time = DateTimeRepresentation::Date,
        );
        assert_eq!(refusals(&diagnostics).len(), 1, "{diagnostics:#?}");
    }

    #[test]
    fn an_inline_union_in_a_response_body_is_refused() {
        // Not reachable as a component root, so this is the response-media arm of the walk and
        // nothing else. A response body is the primary transform position.
        let (_files, diagnostics, _has_errors) = compile_document(
            json!({
                "openapi": "3.1.0",
                "info": { "title": "t", "version": "1" },
                "paths": {
                    "/notices": {
                        "get": {
                            "operationId": "listNotices",
                            "responses": {
                                "200": {
                                    "description": "ok",
                                    "content": {
                                        "application/json": {
                                            "schema": {
                                                "oneOf": [
                                                    {
                                                        "type": "object",
                                                        "properties": {
                                                            "at": {
                                                                "type": "string",
                                                                "format": "date-time"
                                                            }
                                                        }
                                                    },
                                                    {
                                                        "type": "object",
                                                        "properties": {
                                                            "on": {
                                                                "type": "string",
                                                                "format": "date-time"
                                                            }
                                                        }
                                                    }
                                                ]
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }),
            |config| config.types.date_time = DateTimeRepresentation::Date,
        );
        let flagged = refusals(&diagnostics);
        assert_eq!(flagged.len(), 1, "{diagnostics:#?}");
        assert_eq!(
            flagged[0].json_pointer.as_deref(),
            Some("/paths/~1notices/get/responses/200/content/application~1json/schema")
        );
    }

    #[test]
    fn an_inline_union_under_a_method_fetch_forbids_is_not_refused() {
        // The client omits the `trace` operation, so only the `get` beside it carries the union into a codec.
        let operation = |operation_id: &str| {
            json!({
                "operationId": operation_id,
                "responses": {
                    "200": {
                        "description": "ok",
                        "content": {
                            "application/json": {
                                "schema": {
                                    "oneOf": [
                                        { "type": "object", "properties": { "at": { "type": "string", "format": "date-time" } } },
                                        { "type": "object", "properties": { "on": { "type": "string", "format": "date-time" } } }
                                    ]
                                }
                            }
                        }
                    }
                }
            })
        };
        let (_files, diagnostics, _has_errors) = compile_document(
            json!({
                "openapi": "3.1.0",
                "info": { "title": "t", "version": "1" },
                "paths": {
                    "/notices": {
                        "get": operation("listNotices"),
                        "trace": operation("traceNotices")
                    }
                }
            }),
            |config| config.types.date_time = DateTimeRepresentation::Date,
        );
        assert_eq!(
            refusals(&diagnostics)
                .iter()
                .map(|diagnostic| diagnostic.json_pointer.as_deref().unwrap_or_default())
                .collect::<Vec<_>>(),
            ["/paths/~1notices/get/responses/200/content/application~1json/schema"]
        );
    }

    #[test]
    fn a_discriminator_whose_branches_fix_no_literal_is_refused() {
        // The mapping resolves both branches, so the generator knows which codec each wire value
        // selects — but neither branch fixes `kind` to a literal, so the emitted union's own type
        // carries `kind: string` on both arms and the dispatch it would emit never narrows.
        let (_files, diagnostics, _has_errors) = compile_document(
            notice_document(json!({
                "Scheduled": {
                    "type": "object",
                    "required": ["kind", "at"],
                    "properties": {
                        "kind": { "type": "string" },
                        "at": { "type": "string", "format": "date-time" }
                    }
                },
                "Cancelled": {
                    "type": "object",
                    "required": ["kind", "on"],
                    "properties": {
                        "kind": { "type": "string" },
                        "on": { "type": "string", "format": "date-time" }
                    }
                },
                "Notice": {
                    "oneOf": [
                        { "$ref": "#/components/schemas/Scheduled" },
                        { "$ref": "#/components/schemas/Cancelled" }
                    ],
                    "discriminator": {
                        "propertyName": "kind",
                        "mapping": {
                            "scheduled": "#/components/schemas/Scheduled",
                            "cancelled": "#/components/schemas/Cancelled"
                        }
                    }
                }
            })),
            |config| config.types.date_time = DateTimeRepresentation::Date,
        );
        assert_eq!(refusals(&diagnostics).len(), 1, "{diagnostics:#?}");
    }

    #[test]
    fn a_discriminator_whose_branches_fix_a_literal_dispatches() {
        let (files, diagnostics, has_errors) = compile_document(
            notice_document(json!({
                "Scheduled": {
                    "type": "object",
                    "required": ["kind", "at"],
                    "properties": {
                        "kind": { "const": "scheduled" },
                        "at": { "type": "string", "format": "date-time" }
                    }
                },
                "Cancelled": {
                    "type": "object",
                    "required": ["kind", "on"],
                    "properties": {
                        "kind": { "const": "cancelled" },
                        "on": { "type": "string", "format": "date-time" }
                    }
                },
                "Notice": {
                    "oneOf": [
                        { "$ref": "#/components/schemas/Scheduled" },
                        { "$ref": "#/components/schemas/Cancelled" }
                    ],
                    "discriminator": {
                        "propertyName": "kind",
                        "mapping": {
                            "scheduled": "#/components/schemas/Scheduled",
                            "cancelled": "#/components/schemas/Cancelled"
                        }
                    }
                }
            })),
            |config| config.types.date_time = DateTimeRepresentation::Date,
        );
        assert!(!has_errors, "{diagnostics:#?}");
        assert!(refusals(&diagnostics).is_empty(), "{diagnostics:#?}");
        let content = files
            .into_iter()
            .find(|file| file.relative_path == "client/transform/components/notice.ts")
            .expect("notice codec module")
            .content;
        assert!(
            content.contains("value.kind === \"scheduled\""),
            "{content}"
        );
    }

    /// A 3.2 `Notice` over `Scheduled` and `Cancelled` (each requiring a literal `kind`) and an `Other` default branch; `other_kind` is `Other`'s optional `kind` schema and `cancelled_on` the schema of `Cancelled.on`.
    fn default_notice_document(other_kind: Value, cancelled_on: Value) -> Value {
        let mut document = notice_document(json!({
            "Scheduled": {
                "type": "object",
                "required": ["kind", "at"],
                "properties": {
                    "kind": { "const": "scheduled" },
                    "at": { "type": "string", "format": "date-time" }
                }
            },
            "Cancelled": {
                "type": "object",
                "required": ["kind", "on"],
                "properties": { "kind": { "const": "cancelled" }, "on": cancelled_on }
            },
            "Other": {
                "type": "object",
                "required": ["seen"],
                "properties": {
                    "kind": other_kind,
                    "seen": { "type": "string", "format": "date-time" }
                }
            },
            "Notice": {
                "oneOf": [
                    { "$ref": "#/components/schemas/Scheduled" },
                    { "$ref": "#/components/schemas/Cancelled" },
                    { "$ref": "#/components/schemas/Other" }
                ],
                "discriminator": { "propertyName": "kind", "defaultMapping": "Other" }
            }
        }));
        document["openapi"] = json!("3.2.0");
        document
    }

    fn notice_decoder(files: Vec<GeneratedFile>) -> String {
        let content = files
            .into_iter()
            .find(|file| file.relative_path == "client/transform/components/notice.ts")
            .expect("notice codec module")
            .content;
        content
            .lines()
            .find(|line| line.trim_start().starts_with("return value.kind"))
            .expect("decoder dispatch")
            .trim()
            .to_owned()
    }

    #[test]
    fn a_default_mapping_branch_converts_what_no_tag_selects() {
        let (files, diagnostics, has_errors) = compile_document(
            default_notice_document(
                json!({ "enum": ["other"] }),
                json!({ "type": "string", "format": "date-time" }),
            ),
            |config| config.types.date_time = DateTimeRepresentation::Date,
        );
        assert!(!has_errors, "{diagnostics:#?}");
        assert_eq!(
            notice_decoder(files),
            "return value.kind === \"scheduled\" ? decodeScheduled(value, path) : value.kind === \"cancelled\" ? decodeCancelled(value, path) : decodeOther(value, path);"
        );
    }

    #[test]
    fn a_tagged_branch_that_converts_nothing_keeps_its_arm_before_the_default() {
        let (files, diagnostics, has_errors) = compile_document(
            default_notice_document(json!({ "enum": ["other"] }), json!({ "type": "string" })),
            |config| config.types.date_time = DateTimeRepresentation::Date,
        );
        assert!(!has_errors, "{diagnostics:#?}");
        assert_eq!(
            notice_decoder(files),
            "return value.kind === \"scheduled\" ? decodeScheduled(value, path) : value.kind === \"cancelled\" ? value : decodeOther(value, path);"
        );
    }

    #[test]
    fn a_default_mapping_branch_with_an_open_tag_cannot_dispatch() {
        let (_files, diagnostics, _has_errors) = compile_document(
            default_notice_document(
                json!({ "type": "string" }),
                json!({ "type": "string", "format": "date-time" }),
            ),
            |config| config.types.date_time = DateTimeRepresentation::Date,
        );
        let flagged = refusals(&diagnostics);
        assert_eq!(flagged.len(), 1, "{diagnostics:#?}");
        assert!(
            flagged[0]
                .message
                .starts_with("the discriminator's defaultMapping branch 2 does not fix its tag property to a literal"),
            "{}",
            flagged[0].message
        );
        // With a tagged branch as open as the default, the default is not singled out.
        let mut document = default_notice_document(
            json!({ "type": "string" }),
            json!({ "type": "string", "format": "date-time" }),
        );
        document["components"]["schemas"]["Scheduled"]["properties"]["kind"] =
            json!({ "type": "string" });
        let (_files, diagnostics, _has_errors) = compile_document(document, |config| {
            config.types.date_time = DateTimeRepresentation::Date;
        });
        let flagged = refusals(&diagnostics);
        assert_eq!(flagged.len(), 1, "{diagnostics:#?}");
        assert!(
            !flagged[0].message.contains("defaultMapping"),
            "{}",
            flagged[0].message
        );
    }

    #[test]
    fn a_non_string_discriminator_dispatches_on_its_own_literal_type() {
        let (files, diagnostics, has_errors) = compile_document(
            notice_document(json!({
                "Scheduled": {
                    "type": "object",
                    "required": ["kind", "at"],
                    "properties": {
                        "kind": { "type": "integer", "const": 1 },
                        "at": { "type": "string", "format": "date-time" }
                    }
                },
                "Cancelled": {
                    "type": "object",
                    "required": ["kind", "on"],
                    "properties": {
                        "kind": { "type": "integer", "const": 2 },
                        "on": { "type": "string", "format": "date-time" }
                    }
                },
                "Archived": {
                    "type": "object",
                    "required": ["kind", "until"],
                    "properties": {
                        "kind": { "type": "string", "const": "cat" },
                        "until": { "type": "string", "format": "date-time" }
                    }
                },
                "Notice": {
                    "oneOf": [
                        { "$ref": "#/components/schemas/Scheduled" },
                        { "$ref": "#/components/schemas/Cancelled" },
                        { "$ref": "#/components/schemas/Archived" }
                    ],
                    "discriminator": { "propertyName": "kind" }
                }
            })),
            |config| config.types.date_time = DateTimeRepresentation::Date,
        );
        assert!(!has_errors, "{diagnostics:#?}");
        assert!(refusals(&diagnostics).is_empty(), "{diagnostics:#?}");
        let content = files
            .into_iter()
            .find(|file| file.relative_path == "client/transform/components/notice.ts")
            .expect("notice codec module")
            .content;
        assert!(content.contains("value.kind === 1"), "{content}");
        assert!(!content.contains("value.kind === \"1\""), "{content}");
        assert!(content.contains("value.kind === \"cat\""), "{content}");
    }

    #[test]
    fn a_refusable_union_is_not_refused_in_string_mode() {
        let (_files, diagnostics, _has_errors) = compile_document(
            notice_document(json!({
                "Notice": {
                    "oneOf": [
                        {
                            "type": "object",
                            "properties": { "at": { "type": "string", "format": "date-time" } }
                        },
                        {
                            "type": "object",
                            "properties": { "on": { "type": "string", "format": "date-time" } }
                        }
                    ]
                }
            })),
            |_| {},
        );
        assert!(refusals(&diagnostics).is_empty(), "{diagnostics:#?}");
    }

    #[test]
    fn a_union_inside_a_request_body_is_refused_too() {
        let mut document = notice_document(json!({
            "Notice": {
                "oneOf": [
                    {
                        "type": "object",
                        "properties": { "at": { "type": "string", "format": "date-time" } }
                    },
                    {
                        "type": "object",
                        "properties": { "on": { "type": "string", "format": "date-time" } }
                    }
                ]
            }
        }));
        document["paths"]["/notices"]["post"] = json!({
            "operationId": "createNotice",
            "requestBody": {
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object",
                            "properties": { "notice": { "$ref": "#/components/schemas/Notice" } }
                        }
                    }
                }
            },
            "responses": { "204": { "description": "done" } }
        });
        let (_files, diagnostics, _has_errors) = compile_document(document, |config| {
            config.types.date_time = DateTimeRepresentation::Date;
        });
        // Once for the component root, once for nothing else: the body reaches the union through a
        // `$ref`, and a referenced component is walked as its own root exactly once.
        assert_eq!(refusals(&diagnostics).len(), 1, "{diagnostics:#?}");
    }

    /// Compiles a minimal client-enabled document, applying `patch` to the resolved config before
    /// emission. The config guard still refuses non-`string` representations at load time, so the
    /// representation is set on the resolved value — which is exactly what the emitter reads.
    fn compile(patch: fn(&mut ResolvedConfig)) -> Vec<GeneratedFile> {
        let temp = TempDir::new().expect("temp directory");
        let input = temp.path().join("openapi.json");
        let config_path = temp.path().join("oasts.json");
        let document: Value = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/pets": {
                    "get": {
                        "operationId": "listPets",
                        "responses": {
                            "200": {
                                "description": "ok",
                                "content": {
                                    "application/json": {
                                        "schema": { "$ref": "#/components/schemas/Pet" }
                                    }
                                }
                            }
                        }
                    }
                }
            },
            "components": {
                "schemas": {
                    "Pet": {
                        "type": "object",
                        "properties": { "bornAt": { "type": "string", "format": "date-time" } }
                    }
                }
            }
        });
        fs::write(
            &input,
            serde_json::to_vec(&document).expect("document JSON"),
        )
        .expect("write document");
        fs::write(
            &config_path,
            serde_json::to_vec(&json!({
                "schemaVersion": 1,
                "input": { "path": "./openapi.json" },
                "output": "./generated",
                "artifacts": { "types": true, "client": true },
                "client": {},
                "validation": { "engine": "off", "unchecked": "allow" }
            }))
            .expect("config JSON"),
        )
        .expect("write config");
        let mut resolved = load_single(Some(&config_path), temp.path()).expect("config resolves");
        patch(&mut resolved);
        let mut sink = DiagnosticSink::new();
        let graph =
            load_graph(&resolved, &mut InputRecorder::off(), &mut sink).expect("graph loads");
        let ir = parse(&graph, &mut sink).expect("input parses");
        let analyzed = analyze(ir, &resolved, &mut sink);
        let client = build_client_model(&analyzed, &resolved, &mut sink);
        let files = emit_artifacts(
            &analyzed,
            &resolved,
            &graph.source_tuples(),
            Some(&client),
            &mut InputRecorder::off(),
            &mut sink,
        );
        assert!(!sink.has_errors());
        files
    }

    fn find<'files>(files: &'files [GeneratedFile], name: &str) -> Option<&'files GeneratedFile> {
        let wanted = format!("client/transform/{name}");
        files.iter().find(|file| file.relative_path == wanted)
    }

    #[test]
    fn transform_files_are_absent_in_string_mode() {
        let files = compile(|_| {});
        assert!(find(&files, "runtime.ts").is_none());
        assert!(find(&files, "result.ts").is_none());
    }

    #[test]
    fn the_asset_is_byte_verbatim_apart_from_its_import_extension() {
        for patch in [
            |config: &mut ResolvedConfig| config.types.date_time = DateTimeRepresentation::Date,
            |config: &mut ResolvedConfig| config.types.date_time = DateTimeRepresentation::Temporal,
            |config: &mut ResolvedConfig| config.types.date = DateRepresentation::Temporal,
        ] {
            let files = compile(patch);
            let file = find(&files, "runtime.ts").expect("transform runtime asset");
            // The one difference the shared rewrite is allowed to make, and nothing else: strip the
            // extension from both sides and the emitted bytes are the source bytes exactly.
            assert_eq!(
                file.content.replace("from \"./result.js\"", ""),
                TRANSFORM_RUNTIME_TS.replace(ASSET_RESULT_IMPORT, "")
            );
            assert!(file.content.contains(
                "import { type ApplicationPath, type SourcePointer, TransformError } from \"./result.js\";"
            ));
            assert!(!file.content.contains("Generated by Oasts"));
        }
    }

    #[test]
    fn every_codec_the_kernel_exports_is_one_the_emitter_can_name() {
        // `transform_module_imports` lists the codec names a module may bind, and `Direction::codec`
        // is where they come from. A kernel export starting with `decode`/`encode` that the emitter
        // cannot name would be one no module ever aliases — a collision with no local remedy.
        let mut declared: Vec<&str> = Vec::new();
        for line in TRANSFORM_RUNTIME_TS.lines() {
            let Some(rest) = line.strip_prefix("export function ") else {
                continue;
            };
            let name = rest.split(['<', '(']).next().expect("a declared name");
            if name.starts_with("decode") || name.starts_with("encode") {
                declared.push(name);
            }
        }
        declared.sort_unstable();
        let mut aliasable: Vec<String> = transform_module_imports()
            .remove("runtime")
            .expect("the kernel import entry")
            .into_iter()
            .filter(|name| name.starts_with("decode") || name.starts_with("encode"))
            .collect();
        aliasable.sort_unstable();
        assert_eq!(declared, aliasable);
        assert_eq!(Direction::Revive.codec(TransformKind::IntegerBigInt), None);
    }

    #[test]
    fn the_asset_imports_only_siblings_so_nothing_but_the_extension_can_move() {
        let relative = TRANSFORM_RUNTIME_TS
            .lines()
            .filter(|line| line.contains("from \"./") || line.contains("from \"../"))
            .collect::<Vec<_>>();
        assert_eq!(relative.len(), 1, "{relative:?}");
        assert!(relative[0].contains(ASSET_RESULT_IMPORT));
        assert!(!relative[0].contains("from \"../"));
    }

    #[test]
    fn the_generated_reexport_carries_the_configured_runtime_directory_and_extension() {
        let files = compile(|config| {
            config.types.date_time = DateTimeRepresentation::Date;
            config.emit.runtime_directory = "shared".to_owned();
            config.emit.import_extension = ".ts".to_owned();
        });
        let file = find(&files, "result.ts").expect("transform result re-export");
        assert!(file.content.starts_with("// Generated by Oasts"));
        assert!(
            file.content
                .contains("export { TransformError } from \"../../shared/result.ts\";")
        );
        assert!(file.content.contains(
            "export type { ApplicationPath, SourcePointer } from \"../../shared/result.ts\";"
        ));
        // The asset never learns the runtime directory; only the re-export does.
        let asset = find(&files, "runtime.ts").expect("transform runtime asset");
        assert!(!asset.content.contains("shared"));
    }
}

#[cfg(test)]
mod pair_tests {
    use serde_json::{Value, json};

    use super::Diagnostic;
    use super::tests::{compile_document, notice_document};
    use crate::config::{
        DateRepresentation, DateTimeRepresentation, IntegerRepresentation, ResolvedConfig,
    };

    fn date_mode(config: &mut ResolvedConfig) {
        config.types.date_time = DateTimeRepresentation::Date;
    }

    fn temporal_mode(config: &mut ResolvedConfig) {
        config.types.date_time = DateTimeRepresentation::Temporal;
        config.types.date = DateRepresentation::Temporal;
    }

    fn bigint_mode(config: &mut ResolvedConfig) {
        config.types.integer = IntegerRepresentation::Bigint;
    }

    fn date_and_bigint_mode(config: &mut ResolvedConfig) {
        date_mode(config);
        bigint_mode(config);
    }

    /// The emitted pair module for one component, or `None` when the component emits none.
    fn pairs(schemas: Value, base: &str, patch: fn(&mut ResolvedConfig)) -> Option<String> {
        let (files, diagnostics, has_errors) = compile_document(notice_document(schemas), patch);
        // Read off the sink rather than scanning the diagnostics: a closure over a vector that is
        // empty in every passing run is never instantiated, and llvm-cov scores a never-instantiated
        // closure as an uncovered line under the 100%-lines gate.
        assert!(!has_errors, "{diagnostics:#?}");
        files
            .into_iter()
            .find(|file| file.relative_path == format!("client/transform/components/{base}.ts"))
            .map(|file| file.content)
    }

    #[test]
    fn a_component_shadowing_the_representation_global_is_aliased_not_refused() {
        // `at: Date` meant the imported component before this — a `{ label: string }` object where
        // a `Date` was promised. It compiled, which is what made it dangerous. Refusing the document
        // would have been wrong too: the name is the document's, and the alias is file-local.
        let (files, diagnostics, has_errors) = compile_document(
            notice_document(json!({
                "Date": {
                    "type": "object",
                    "required": ["label"],
                    "properties": { "label": { "type": "string" } }
                },
                "Notice": {
                    "type": "object",
                    "required": ["at", "d"],
                    "properties": {
                        "at": { "type": "string", "format": "date-time" },
                        "d": { "$ref": "#/components/schemas/Date" }
                    }
                }
            })),
            date_mode,
        );

        assert!(!has_errors, "{diagnostics:#?}");
        let notice = files
            .iter()
            .find(|file| file.relative_path == "types/components/notice.ts")
            .expect("the component module");
        assert!(
            notice.content.contains("import type { Date as "),
            "{}",
            notice.content
        );
        assert!(notice.content.contains("at: Date;"), "{}", notice.content);
    }

    #[test]
    fn a_component_named_for_a_result_import_aliases_the_import() {
        // Two `import type { ApplicationPath }` in one module before this. The document owns the
        // name; the compiler's own import is what gives way, and only inside this file.
        let content = pairs(
            json!({
                "ApplicationPath": {
                    "type": "object",
                    "required": ["at"],
                    "properties": { "at": { "type": "string", "format": "date-time" } }
                },
                "Notice": { "$ref": "#/components/schemas/ApplicationPath" }
            }),
            "applicationpath",
            date_mode,
        )
        .expect("a converting component emits a pair module");
        assert!(
            content.contains(
                "import type { ApplicationPath as ApplicationPathBody } from \"../result"
            ),
            "{content}"
        );
        assert!(
            content.contains("path: ApplicationPathBody = []"),
            "{content}"
        );
    }

    #[test]
    fn a_component_whose_codec_names_a_kernel_export_aliases_the_kernel() {
        // `decodeInstant` was both this module's own export and the kernel import it calls.
        let content = pairs(
            json!({
                "Instant": {
                    "type": "object",
                    "required": ["at"],
                    "properties": { "at": { "type": "string", "format": "date-time" } }
                },
                "Notice": { "$ref": "#/components/schemas/Instant" }
            }),
            "instant",
            temporal_mode,
        )
        .expect("a converting component emits a pair module");
        assert!(
            content.contains("decodeInstant as decodeInstantBody"),
            "{content}"
        );
        assert!(
            content.contains("export function decodeInstant("),
            "{content}"
        );
        assert!(content.contains("decodeInstantBody(value.at"), "{content}");
    }

    #[test]
    fn integer_bigint_pairs_call_the_int64_kernel_codecs() {
        let content = pairs(
            json!({
                "Dated": {
                    "type": "object",
                    "required": ["at"],
                    "properties": {
                        "at": { "type": "string", "format": "date-time" }
                    }
                },
                "Notice": {
                    "type": "object",
                    "required": ["id", "at", "dated", "requestId", "responseId"],
                    "properties": {
                        "id": {
                            "oneOf": [
                                { "type": "integer", "format": "int64" },
                                { "type": "string" }
                            ]
                        },
                        "at": { "type": "string", "format": "date-time" },
                        "dated": { "$ref": "#/components/schemas/Dated" },
                        "requestId": {
                            "type": "integer",
                            "format": "int64",
                            "writeOnly": true
                        },
                        "responseId": {
                            "type": "integer",
                            "format": "int64",
                            "readOnly": true
                        }
                    }
                }
            }),
            "notice",
            date_and_bigint_mode,
        )
        .expect("a bigint int64 component emits a pair module");
        assert!(
            content.contains("decodeInt64")
                && content.contains("encodeInt64")
                && content.contains("from \"../runtime.js\";"),
            "{content}"
        );
        assert!(content.contains("decodeInt64(value.id"), "{content}");
        assert!(content.contains("encodeInt64(value.id"), "{content}");
        assert!(
            content.contains("export function reviveNotice("),
            "{content}"
        );
        assert!(
            content.contains("export function reviveNoticeRequest("),
            "{content}"
        );
        assert!(
            content.contains("export function reviveNoticeResponse("),
            "{content}"
        );
        assert!(
            content.contains("typeof value.id === \"bigint\" ? encodeInt64(value.id"),
            "{content}"
        );
    }

    #[test]
    fn non_json_component_encoder_parenthesizes_inlined_object_array_items() {
        let content = pairs(
            json!({
                "Counter": {
                    "type": "object",
                    "required": ["id"],
                    "properties": {
                        "id": { "type": "integer", "format": "int64" }
                    }
                },
                "Item": {
                    "type": "object",
                    "required": ["at", "counter"],
                    "properties": {
                        "at": { "type": "string", "format": "date-time" },
                        "counter": { "$ref": "#/components/schemas/Counter" }
                    }
                },
                "Collection": {
                    "type": "object",
                    "required": ["items"],
                    "properties": {
                        "items": {
                            "type": "array",
                            "items": { "$ref": "#/components/schemas/Item" }
                        }
                    }
                },
                "Notice": { "$ref": "#/components/schemas/Collection" }
            }),
            "collection",
            date_and_bigint_mode,
        )
        .expect("a converting component emits a pair module");
        let non_json = content
            .split_once("export function encodeCollectionNonJson")
            .map(|(_, body)| body)
            .expect("non-JSON component encoder");
        assert!(non_json.contains(".map((item0, index0) => ({"), "{content}");
        assert!(
            non_json.contains("encodeDateTimeDate(item0.at"),
            "{content}"
        );
        assert!(!non_json.contains("encodeInt64"), "{content}");
    }

    #[test]
    fn integer_number_default_emits_no_wire_twin_or_pair() {
        let (files, diagnostics, has_errors) = compile_document(
            notice_document(json!({
                "Notice": {
                    "type": "object",
                    "required": ["id"],
                    "properties": {
                        "id": { "type": "integer", "format": "int64" }
                    }
                }
            })),
            |_| {},
        );
        assert!(!has_errors, "{diagnostics:#?}");
        let notice = files
            .iter()
            .find(|file| file.relative_path == "types/components/notice.ts")
            .expect("notice type module");
        assert!(notice.content.contains("id: number;"), "{}", notice.content);
        assert!(!notice.content.contains("NoticeWire"), "{}", notice.content);
        assert!(
            files
                .iter()
                .all(|file| file.relative_path != "client/transform/components/notice.ts")
        );
    }

    #[test]
    fn a_component_whose_codec_name_is_never_imported_keeps_the_plain_name() {
        // `Instant` converts only through a `$ref`, so its module calls a sibling pair and imports
        // no kernel codec — nothing to give way to, and the emitted call stays unaliased.
        let content = pairs(
            json!({
                "Stamp": {
                    "type": "object",
                    "required": ["at"],
                    "properties": { "at": { "type": "string", "format": "date-time" } }
                },
                "Instant": {
                    "type": "object",
                    "required": ["stamp"],
                    "properties": { "stamp": { "$ref": "#/components/schemas/Stamp" } }
                },
                "Notice": { "$ref": "#/components/schemas/Instant" }
            }),
            "instant",
            temporal_mode,
        )
        .expect("a converting component emits a pair module");
        assert!(!content.contains("as decodeInstantBody"), "{content}");
        assert!(content.contains("decodeStamp(value.stamp"), "{content}");
    }

    #[test]
    fn a_converting_property_named_proto_uses_a_computed_key() {
        // `__proto__: v` and `"__proto__": v` both invoke the prototype setter in a value literal,
        // so either spelling would emit an object without the own property its type declares.
        let content = pairs(
            json!({
                "Notice": {
                    "type": "object",
                    "required": ["__proto__"],
                    "properties": { "__proto__": { "type": "string", "format": "date-time" } }
                }
            }),
            "notice",
            |config| config.types.date_time = DateTimeRepresentation::Date,
        )
        .expect("a pair module");

        assert!(
            content.contains("[\"__proto__\"]: decodeDateTimeDate("),
            "{content}"
        );
        assert!(!content.contains("\n    __proto__:"), "{content}");
    }

    #[test]
    fn merged_allof_branches_assign_a_shared_property_once() {
        let content = pairs(
            json!({
                "Notice": {
                    "allOf": [
                        {
                            "type": "object",
                            "required": ["at"],
                            "properties": { "at": { "type": "string", "format": "date-time" } }
                        },
                        {
                            "type": "object",
                            "required": ["at"],
                            "properties": { "at": { "type": "string", "format": "date-time" } }
                        }
                    ]
                }
            }),
            "notice",
            |config| config.types.date_time = DateTimeRepresentation::Date,
        )
        .expect("a pair module");

        // A duplicate key is not a style problem: TypeScript refuses the object literal outright.
        let decode = content
            .split("export function encodeNotice")
            .next()
            .expect("the decode half");
        assert_eq!(
            decode.matches("at: decodeDateTimeDate(").count(),
            1,
            "{content}"
        );
    }

    #[test]
    fn a_converting_index_signature_converts_beside_declared_properties() {
        let (files, diagnostics, has_errors) = compile_document(
            notice_document(json!({
                "Notice": {
                    "type": "object",
                    "required": ["at"],
                    "properties": { "at": { "type": "string", "format": "date-time" } },
                    "additionalProperties": { "type": "string", "format": "date-time" }
                }
            })),
            |config| config.types.date_time = DateTimeRepresentation::Date,
        );

        assert!(!has_errors, "{diagnostics:#?}");
        assert!(
            unconvertible_messages(&diagnostics).is_empty(),
            "{diagnostics:#?}"
        );
        let content = files
            .into_iter()
            .find(|file| file.relative_path == "client/transform/components/notice.ts")
            .expect("notice codec module")
            .content;
        // The declared member keeps its own conversion and the entries pass skips it, so no key is
        // converted twice and none is left a wire string.
        assert!(
            content.contains(
                "Object.fromEntries(Object.entries(value).filter(([key0]) => ![\"at\"].includes(key0)).map(([key0, entry0]) => [key0, decodeDateTimeDate(entry0,"
            ),
            "{content}"
        );
        assert!(
            content.contains("at: decodeDateTimeDate(value.at,"),
            "{content}"
        );
    }

    /// Every message the unconvertible-transform refusal emitted. A loop rather than an iterator
    /// chain, for the reason `shadow_messages` gives.
    fn unconvertible_messages(diagnostics: &[Diagnostic]) -> Vec<&str> {
        let mut messages = Vec::new();
        for diagnostic in diagnostics {
            if diagnostic.code == "OASTS4302" {
                messages.push(diagnostic.message.as_str());
            }
        }
        messages
    }

    #[test]
    fn a_pattern_matched_on_containment_converts_the_keys_it_shares_with_a_property() {
        // An unanchored pattern types every key containing it, which includes a declared one. Both
        // are the same type, so the property keeps its own conversion and the pass takes the rest.
        let (files, diagnostics, has_errors) = compile_document(
            notice_document(json!({
                "Notice": {
                    "type": "object",
                    "required": ["created-at"],
                    "properties": {
                        "created-at": { "type": "string", "format": "date-time" }
                    },
                    "patternProperties": {
                        "-at": { "type": "string", "format": "date-time" }
                    }
                }
            })),
            date_mode,
        );

        assert!(!has_errors, "{diagnostics:#?}");
        assert!(
            unconvertible_messages(&diagnostics).is_empty(),
            "{diagnostics:#?}"
        );
        let content = files
            .into_iter()
            .find(|file| file.relative_path == "client/transform/components/notice.ts")
            .expect("notice codec module")
            .content;
        // Both selections at once: the declared member is skipped because its own part converts it,
        // and every other key has to be one the pattern claims.
        assert!(
            content.contains(
                ".filter(([key0]) => ![\"created-at\"].includes(key0) && key0.includes(\"-at\"))"
            ),
            "{content}"
        );
    }

    #[test]
    fn one_all_of_branchs_pass_does_not_undo_anothers() {
        // Each branch contributes its own pass over the same value, so a pass that wrote back the
        // keys it does not convert would overwrite the other branch's converted values with wire
        // strings — under a type that says both are converted.
        let (files, diagnostics, has_errors) = compile_document(
            notice_document(json!({
                "Notice": {
                    "allOf": [
                        {
                            "type": "object",
                            "patternProperties": {
                                "^x-": { "type": "string", "format": "date-time" }
                            }
                        },
                        {
                            "type": "object",
                            "patternProperties": {
                                "^y-": { "type": "string", "format": "date-time" }
                            }
                        }
                    ]
                }
            })),
            date_mode,
        );

        assert!(!has_errors, "{diagnostics:#?}");
        let content = files
            .into_iter()
            .find(|file| file.relative_path == "client/transform/components/notice.ts")
            .expect("notice codec module")
            .content;
        for prefix in ["x-", "y-"] {
            assert!(
                content.contains(&format!(
                    ".filter(([key0]) => key0.startsWith(\"{prefix}\")).map(([key0, entry0]) => [key0, decodeDateTimeDate("
                )),
                "{content}"
            );
        }
        assert!(!content.contains(": entry0"), "{content}");
    }

    #[test]
    fn a_component_named_after_a_response_codec_is_imported_under_an_alias() {
        // The sibling a codec module calls is only known once the walk has run, so this collision
        // cannot be settled by the alias pass that precedes it — the module renders twice.
        let (files, diagnostics, has_errors) = compile_document(
            json!({
                "openapi": "3.1.0",
                "info": { "title": "t", "version": "1" },
                "paths": {
                    "/notices": {
                        "get": {
                            "operationId": "listNotices",
                            "responses": {
                                "200": {
                                    "description": "ok",
                                    "content": {
                                        "application/json": {
                                            "schema": {
                                                "type": "object",
                                                "properties": {
                                                    "nested": {
                                                        "$ref": "#/components/schemas/ListNoticesResponse200"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                },
                "components": {
                    "schemas": {
                        "ListNoticesResponse200": {
                            "type": "object",
                            "properties": { "at": { "type": "string", "format": "date-time" } }
                        }
                    }
                }
            }),
            date_mode,
        );

        assert!(!has_errors, "{diagnostics:#?}");
        let content = files
            .into_iter()
            .find(|file| file.relative_path == "client/transform/operations/listnotices.ts")
            .expect("operation codec module")
            .content;
        assert!(
            content.contains(
                "import { decodeListNoticesResponse200 as decodeListNoticesResponse200Body } from \"../components/listnoticesresponse200.js\";"
            ),
            "{content}"
        );
        // Unaliased, the call resolved to the function being declared: TS2440 on the import, and an
        // unbounded self-recursion where it compiled.
        assert!(
            content.contains("nested: decodeListNoticesResponse200Body(value.nested"),
            "{content}"
        );
    }

    #[test]
    fn a_key_selected_pass_spreads_after_the_branch_that_rebuilds_the_value() {
        // A branch converting the whole value spreads every key back, converted or not, so it would
        // revert a pass that ran before it. A pass writes only what it converts, so ordering it
        // last is the only order in which both survive. A union is the branch shape that still
        // reaches this: an object-shaped one contributes its keys individually instead.
        let (files, diagnostics, has_errors) = compile_document(
            notice_document(json!({
                // `at` is required because a whole-value branch declaring it optional is refused:
                // its converted value would be spread beside the unconverted one.
                "Reminder": {
                    "type": "object",
                    "required": ["kind", "at"],
                    "properties": {
                        "kind": { "type": "string", "const": "reminder" },
                        "at": { "type": "string", "format": "date-time" }
                    }
                },
                "Digest": {
                    "type": "object",
                    "required": ["kind"],
                    "properties": {
                        "kind": { "type": "string", "const": "digest" },
                        "on": { "type": "string" }
                    }
                },
                "Base": {
                    "oneOf": [
                        { "$ref": "#/components/schemas/Reminder" },
                        { "$ref": "#/components/schemas/Digest" }
                    ],
                    "discriminator": { "propertyName": "kind" }
                },
                "Notice": {
                    "allOf": [
                        {
                            "type": "object",
                            "patternProperties": {
                                "^x-": { "type": "string", "format": "date-time" }
                            }
                        },
                        { "$ref": "#/components/schemas/Base" }
                    ]
                }
            })),
            date_mode,
        );

        assert!(!has_errors, "{diagnostics:#?}");
        let content = files
            .into_iter()
            .find(|file| file.relative_path == "client/transform/components/notice.ts")
            .expect("notice codec module")
            .content;
        let base = content
            .find("...decodeBase(value, path)")
            .expect("the ref base");
        let pass = content
            .find("Object.fromEntries")
            .expect("the key-selected pass");
        assert!(base < pass, "the pass must assign last: {content}");
    }

    #[test]
    fn a_pattern_no_test_can_select_is_refused_when_something_else_converts_its_keys() {
        // The parser gives a pattern beside an index signature no key type, so no emitted test can
        // hold its keys back from the index signature's own conversion — which would convert a
        // value the document says is a plain string, and throw on it.
        let (_files, diagnostics, has_errors) = compile_document(
            notice_document(json!({
                "Notice": {
                    "type": "object",
                    "required": ["at"],
                    "properties": { "at": { "type": "string", "format": "date-time" } },
                    "patternProperties": { "^x-": { "type": "string" } },
                    "additionalProperties": { "type": "string", "format": "date-time" }
                }
            })),
            date_mode,
        );

        assert!(has_errors, "{diagnostics:#?}");
        let messages = unconvertible_messages(&diagnostics);
        assert_eq!(messages.len(), 1, "{diagnostics:#?}");
        assert!(
            messages[0].contains("pattern property '^x-' types the keys it shares with"),
            "{messages:?}"
        );
    }

    #[test]
    fn a_non_converting_signature_typed_the_same_as_a_converting_one_is_not_refused() {
        // `CON` cannot become a file, so it gets no type and `$ref`s to it render as `unknown`, yet
        // it still converts. A pattern that is `unknown` too gives the shared keys one type and is
        // let through; a `string` pattern disagrees with it and is refused.
        for (pattern, refused) in [(json!({}), false), (json!({ "type": "string" }), true)] {
            let (_files, diagnostics, _has_errors) = compile_document(
                notice_document(json!({
                    "CON": { "type": "string", "format": "date-time" },
                    "Notice": {
                        "type": "object",
                        "patternProperties": { "^x-": pattern },
                        "additionalProperties": { "$ref": "#/components/schemas/CON" }
                    }
                })),
                date_mode,
            );

            assert!(
                diagnostics.iter().any(|d| d.code == "OASTS4001"),
                "{diagnostics:#?}"
            );
            let messages = unconvertible_messages(&diagnostics);
            if refused {
                assert_eq!(messages.len(), 1, "{diagnostics:#?}");
                assert!(
                    messages[0].contains(
                        "pattern property '^x-' types the keys it shares with the index signature as 'string' while that one types them as 'unknown'"
                    ),
                    "{messages:?}"
                );
            } else {
                assert!(messages.is_empty(), "{diagnostics:#?}");
            }
        }
    }

    #[test]
    fn a_property_one_branch_declares_is_checked_against_another_branchs_index_signature() {
        // An intersection types a key by every member covering it, so a `string` property under
        // another branch's `[key: string]: Date` is the same contradiction as one inside a single
        // object. Nothing inhabits it, so no codec is right: converting the key throws on a real
        // string, and leaving it alone emits an object literal `tsc` rejects.
        for referenced in [true, false] {
            let branch = if referenced {
                json!({ "$ref": "#/components/schemas/Held" })
            } else {
                json!({ "type": "object", "properties": { "id": { "type": "string" } } })
            };
            let (_files, diagnostics, has_errors) = compile_document(
                notice_document(json!({
                    "Held": { "type": "object", "properties": { "id": { "type": "string" } } },
                    "Notice": {
                        "allOf": [
                            branch,
                            {
                                "type": "object",
                                "additionalProperties": {
                                    "type": "string",
                                    "format": "date-time"
                                }
                            }
                        ]
                    }
                })),
                date_mode,
            );

            assert!(has_errors, "referenced={referenced}: {diagnostics:#?}");
            let messages = unconvertible_messages(&diagnostics);
            assert_eq!(
                messages.len(),
                1,
                "referenced={referenced}: {diagnostics:#?}"
            );
            assert!(
                messages[0]
                    .starts_with("property 'id' is typed 'string' while the index signature"),
                "referenced={referenced}: {messages:?}"
            );
        }
    }

    #[test]
    fn a_whole_value_branch_declaring_an_optional_converting_property_is_refused() {
        // The branch has no keys to give one at a time, so its `at?: Date` is spread whole beside
        // the value's own `at?: string` and the merged property types as both. Requiring it is what
        // makes the spread override instead, which is why only the optional form is refused.
        for (required, inline, composed) in [
            (false, false, false),
            (true, false, false),
            (false, true, false),
            (false, false, true),
        ] {
            let (_files, diagnostics, has_errors) = compile_document(
                notice_document(json!({
                    "Reminder": {
                        "type": "object",
                        "required": if required { json!(["kind", "at"]) } else { json!(["kind"]) },
                        "properties": {
                            "kind": { "type": "string", "const": "reminder" },
                            "at": { "type": "string", "format": "date-time" }
                        }
                    },
                    "Digest": {
                        "type": "object",
                        "required": ["kind"],
                        "properties": {
                            "kind": { "type": "string", "const": "digest" },
                            "on": { "type": "string" }
                        }
                    },
                    // One row wraps a branch in its own `allOf`, which is where a union's branch
                    // declares its properties through a composition rather than directly.
                    "Either": {
                        "oneOf": [
                            if composed {
                                json!({ "allOf": [{ "$ref": "#/components/schemas/Reminder" }] })
                            } else {
                                json!({ "$ref": "#/components/schemas/Reminder" })
                            },
                            { "$ref": "#/components/schemas/Digest" }
                        ],
                        "discriminator": { "propertyName": "kind" }
                    },
                    // The union sits inline in one row and behind a `$ref` in the other: a branch
                    // reaches `bases` either way, and only the reference resolves through a target.
                    "Notice": {
                        "allOf": [
                            if inline {
                                json!({
                                    "oneOf": [
                                        { "$ref": "#/components/schemas/Reminder" },
                                        { "$ref": "#/components/schemas/Digest" }
                                    ],
                                    "discriminator": { "propertyName": "kind" }
                                })
                            } else {
                                json!({ "$ref": "#/components/schemas/Either" })
                            },
                            { "type": "object", "properties": { "id": { "type": "string" } } }
                        ]
                    }
                })),
                date_mode,
            );

            assert_eq!(
                has_errors, !required,
                "required={required}: {diagnostics:#?}"
            );
            let messages = unconvertible_messages(&diagnostics);
            if required {
                assert!(messages.is_empty(), "{messages:?}");
            } else {
                assert_eq!(messages.len(), 1, "{diagnostics:#?}");
                assert!(
                    messages[0].starts_with(
                        "this branch converts as a whole value and declares 'at' optional"
                    ),
                    "{messages:?}"
                );
            }
        }
    }

    #[test]
    fn a_whole_value_branch_reaching_one_schema_twice_walks_on_to_a_later_optional_property() {
        // `Reminder` is reached directly and again through `Late`'s `allOf`. Its own `at` is
        // required, so neither visit names it, and the walk goes on to the optional `due` that `Late`
        // adds beside it.
        let (_files, diagnostics, has_errors) = compile_document(
            notice_document(json!({
                "Reminder": {
                    "type": "object",
                    "required": ["at"],
                    "properties": { "at": { "type": "string", "format": "date-time" } }
                },
                "Late": {
                    "allOf": [
                        { "$ref": "#/components/schemas/Reminder" },
                        {
                            "type": "object",
                            "properties": { "due": { "type": "string", "format": "date-time" } }
                        }
                    ]
                },
                "Either": {
                    "anyOf": [
                        { "$ref": "#/components/schemas/Reminder" },
                        { "$ref": "#/components/schemas/Late" }
                    ]
                },
                "Notice": {
                    "allOf": [
                        { "$ref": "#/components/schemas/Either" },
                        { "type": "object", "properties": { "id": { "type": "string" } } }
                    ]
                }
            })),
            date_mode,
        );

        assert!(has_errors, "{diagnostics:#?}");
        let messages = unconvertible_messages(&diagnostics);
        assert_eq!(messages.len(), 1, "{diagnostics:#?}");
        assert!(
            messages[0]
                .starts_with("this branch converts as a whole value and declares 'due' optional"),
            "{messages:?}"
        );
    }

    #[test]
    fn two_branches_typing_one_key_differently_are_refused() {
        // Same rule as two signatures inside one object: whichever pass runs last decides, and the
        // merged type declares both, so nothing inhabits it.
        let (_files, diagnostics, has_errors) = compile_document(
            notice_document(json!({
                "Notice": {
                    "allOf": [
                        {
                            "type": "object",
                            "patternProperties": {
                                "^x-": { "type": "string", "format": "date-time" }
                            }
                        },
                        { "type": "object", "patternProperties": { "^x-y": { "type": "string" } } }
                    ]
                }
            })),
            date_mode,
        );

        assert!(has_errors, "{diagnostics:#?}");
        let messages = unconvertible_messages(&diagnostics);
        assert_eq!(messages.len(), 1, "{diagnostics:#?}");
        assert!(
            messages[0].contains(
                "in another branch of this allOf as 'Date' while that one types them as 'string'"
            ),
            "{messages:?}"
        );
    }

    #[test]
    fn two_branches_typing_one_key_the_same_way_are_not_refused() {
        // Where one object would be refused — one pass cannot apply two patterns to a key — a merge
        // emits one pass per branch, and passes that agree produce the same value whichever runs
        // last. A component `allOf`-ed twice is an ordinary document, not a contradiction.
        let (_files, diagnostics, has_errors) = compile_document(
            notice_document(json!({
                "Map": {
                    "type": "object",
                    "additionalProperties": { "type": "string", "format": "date-time" }
                },
                "Notice": {
                    "allOf": [
                        { "$ref": "#/components/schemas/Map" },
                        { "$ref": "#/components/schemas/Map" }
                    ]
                }
            })),
            date_mode,
        );

        assert!(!has_errors, "{diagnostics:#?}");
        assert!(
            unconvertible_messages(&diagnostics).is_empty(),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn a_nested_all_of_does_not_report_the_same_refusal_twice() {
        // The inner `allOf` is visited in its own right and again flattened into the outer merge.
        let (_files, diagnostics, has_errors) = compile_document(
            notice_document(json!({
                "Notice": {
                    "allOf": [
                        {
                            "allOf": [
                                { "type": "object", "properties": { "id": { "type": "string" } } },
                                {
                                    "type": "object",
                                    "additionalProperties": {
                                        "type": "string",
                                        "format": "date-time"
                                    }
                                }
                            ]
                        }
                    ]
                }
            })),
            date_mode,
        );

        assert!(has_errors, "{diagnostics:#?}");
        assert_eq!(
            unconvertible_messages(&diagnostics).len(),
            1,
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn a_property_agreeing_with_another_branchs_index_signature_is_not_refused() {
        // The merged form the fixture carries: the referenced property converts to the same type
        // the signature promises, so one pass over the other keys delivers exactly what is declared.
        let (_files, diagnostics, has_errors) = compile_document(
            notice_document(json!({
                "Held": {
                    "type": "object",
                    "properties": { "at": { "type": "string", "format": "date-time" } }
                },
                "Notice": {
                    "allOf": [
                        { "$ref": "#/components/schemas/Held" },
                        {
                            "type": "object",
                            "additionalProperties": { "type": "string", "format": "date-time" }
                        }
                    ]
                }
            })),
            date_mode,
        );

        assert!(!has_errors, "{diagnostics:#?}");
        assert!(
            unconvertible_messages(&diagnostics).is_empty(),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn a_pattern_that_types_every_key_converts_without_testing_one() {
        // `$` matches at the end of every string, so its index signature is `[key: string]` and its
        // conversion covers every key — the same shape a converting `additionalProperties` emits.
        let (files, diagnostics, has_errors) = compile_document(
            notice_document(json!({
                "Notice": {
                    "type": "object",
                    "patternProperties": {
                        "$": { "type": "string", "format": "date-time" }
                    }
                }
            })),
            date_mode,
        );

        assert!(!has_errors, "{diagnostics:#?}");
        let content = files
            .into_iter()
            .find(|file| file.relative_path == "client/transform/components/notice.ts")
            .expect("notice codec module")
            .content;
        assert!(
            content.contains(
                "return Object.fromEntries(Object.entries(value).map(([key0, entry0]) => [key0, decodeDateTimeDate(entry0,"
            ),
            "{content}"
        );
        assert!(!content.contains(" ? "), "{content}");
    }

    #[test]
    fn a_pattern_with_no_index_signature_leaves_the_index_signature_pass_alone() {
        // The pattern declares no key type beside an index signature, so it promises nothing and
        // selects nothing; the index signature's own conversion still covers every key.
        let (files, diagnostics, has_errors) = compile_document(
            notice_document(json!({
                "Notice": {
                    "type": "object",
                    "patternProperties": {
                        "^x-": { "type": "string", "format": "date-time" }
                    },
                    "additionalProperties": { "type": "string", "format": "date-time" }
                }
            })),
            date_mode,
        );

        assert!(!has_errors, "{diagnostics:#?}");
        let content = files
            .into_iter()
            .find(|file| file.relative_path == "client/transform/components/notice.ts")
            .expect("notice codec module")
            .content;
        assert!(!content.contains("startsWith"), "{content}");
        assert!(
            content.contains(
                "Object.entries(value).map(([key0, entry0]) => [key0, decodeDateTimeDate(entry0,"
            ),
            "{content}"
        );
    }

    #[test]
    fn two_converting_patterns_that_can_match_one_key_are_refused() {
        // `x--at` matches both, and one pass over the keys can apply only one conversion.
        let (_files, diagnostics, has_errors) = compile_document(
            notice_document(json!({
                "Notice": {
                    "type": "object",
                    "patternProperties": {
                        "^x-": { "type": "string", "format": "date-time" },
                        "-at": { "type": "string", "format": "date-time" }
                    }
                }
            })),
            date_mode,
        );

        assert!(has_errors, "{diagnostics:#?}");
        let messages = unconvertible_messages(&diagnostics);
        assert_eq!(messages.len(), 1, "{diagnostics:#?}");
        assert!(
            messages[0].contains("both apply a date/time transform"),
            "{messages:?}"
        );
    }

    #[test]
    fn two_converting_patterns_with_disjoint_prefixes_both_convert() {
        // No key starts with both, so neither conversion can claim a key the other does.
        let (files, diagnostics, has_errors) = compile_document(
            notice_document(json!({
                "Notice": {
                    "type": "object",
                    "patternProperties": {
                        "^x-": { "type": "string", "format": "date-time" },
                        "^y-": { "type": "string", "format": "date-time" }
                    }
                }
            })),
            date_mode,
        );

        assert!(!has_errors, "{diagnostics:#?}");
        let content = files
            .into_iter()
            .find(|file| file.relative_path == "client/transform/components/notice.ts")
            .expect("notice codec module")
            .content;
        // One pass over the keys either pattern claims, dispatching between them inside it.
        assert!(
            content.contains(
                ".filter(([key0]) => key0.startsWith(\"x-\") || key0.startsWith(\"y-\"))"
            ),
            "{content}"
        );
        assert!(
            content.contains("key0.startsWith(\"x-\") ? decode"),
            "{content}"
        );
    }

    #[test]
    fn an_index_signature_that_disagrees_with_a_converting_pattern_is_refused() {
        // `x--at` matches both, so it would have to be both a `Date` and a `string`.
        let (_files, diagnostics, has_errors) = compile_document(
            notice_document(json!({
                "Notice": {
                    "type": "object",
                    "patternProperties": {
                        "^x-": { "type": "string", "format": "date-time" },
                        "-at": { "type": "string" }
                    }
                }
            })),
            date_mode,
        );

        assert!(has_errors, "{diagnostics:#?}");
        let messages = unconvertible_messages(&diagnostics);
        assert_eq!(messages.len(), 1, "{diagnostics:#?}");
        assert!(
            messages[0].contains("types the keys it shares with"),
            "{messages:?}"
        );
    }

    #[test]
    fn a_property_outside_a_converting_patterns_keys_is_left_alone() {
        // `note` does not start with `x-`, so the index signature never types it and its own type
        // is nobody else's business.
        let (files, diagnostics, has_errors) = compile_document(
            notice_document(json!({
                "Notice": {
                    "type": "object",
                    "required": ["note"],
                    "properties": { "note": { "type": "string" } },
                    "patternProperties": {
                        "^x-": { "type": "string", "format": "date-time" }
                    }
                }
            })),
            date_mode,
        );

        assert!(!has_errors, "{diagnostics:#?}");
        let content = files
            .into_iter()
            .find(|file| file.relative_path == "client/transform/components/notice.ts")
            .expect("notice codec module")
            .content;
        assert!(
            content.contains(
                ".filter(([key0]) => ![\"note\"].includes(key0) && key0.startsWith(\"x-\"))"
            ),
            "{content}"
        );
    }

    #[test]
    fn a_declared_property_the_index_signature_cannot_type_is_refused() {
        // The emitted declaration is an intersection, so `note` would have to be a `Date` too. The
        // codec is where TypeScript would say so, which is why this is refused before one is built.
        let (_files, diagnostics, has_errors) = compile_document(
            notice_document(json!({
                "Notice": {
                    "type": "object",
                    "required": ["at"],
                    "properties": {
                        "at": { "type": "string", "format": "date-time" },
                        "note": { "type": "string" }
                    },
                    "additionalProperties": { "type": "string", "format": "date-time" }
                }
            })),
            |config| config.types.date_time = DateTimeRepresentation::Date,
        );

        assert!(has_errors, "{diagnostics:#?}");
        let messages = unconvertible_messages(&diagnostics);
        assert_eq!(
            messages.len(),
            1,
            "only the mismatched one: {diagnostics:#?}"
        );
        assert!(messages[0].contains("property 'note'"), "{messages:?}");
        assert!(messages[0].contains("'Date'"), "{messages:?}");
    }

    #[test]
    fn a_converting_pattern_property_converts_the_keys_it_types() {
        // Emitted `{ [key: `x-${string}`]: Date }` and no codec at all before this: the index
        // signature promised a converted value nothing ever converted.
        let (files, diagnostics, has_errors) = compile_document(
            notice_document(json!({
                "Notice": {
                    "type": "object",
                    "patternProperties": {
                        "^x-": { "type": "string", "format": "date-time" }
                    }
                }
            })),
            date_mode,
        );

        assert!(!has_errors, "{diagnostics:#?}");
        assert!(
            unconvertible_messages(&diagnostics).is_empty(),
            "{diagnostics:#?}"
        );
        let content = files
            .into_iter()
            .find(|file| file.relative_path == "client/transform/components/notice.ts")
            .expect("notice codec module")
            .content;
        // The key test is the template-literal key's own match rule, and a key it rejects is left
        // out of the pass entirely rather than written back unconverted. `Object.assign` preserves
        // the converted entry type beside the source's broad unknown index signature.
        assert!(
            content.contains(
                "Object.entries(value).filter(([key0]) => key0.startsWith(\"x-\")).map(([key0, entry0]) => [key0, decodeDateTimeDate(entry0, P0, pushPath(path, key0))] as const)"
            ),
            "{content}"
        );
        assert!(content.contains("return Object.assign("), "{content}");
    }

    #[test]
    fn a_pattern_property_that_declares_no_index_signature_is_left_alone() {
        // The types emitter renders a signature only for a pattern it can turn into a key type.
        // One it cannot declares nothing, so nothing promises a converted value and nothing is
        // refused — reachability and that rendering have to agree on which patterns count.
        let (_files, diagnostics, has_errors) = compile_document(
            notice_document(json!({
                "Notice": {
                    "type": "object",
                    "patternProperties": {
                        "^x-[0-9]+$": { "type": "string", "format": "date-time" }
                    }
                }
            })),
            date_mode,
        );

        assert!(!has_errors, "{diagnostics:#?}");
        assert!(
            unconvertible_messages(&diagnostics).is_empty(),
            "{diagnostics:#?}"
        );
    }

    /// The union-dispatch expression a `Notice` component compiles its decode to.
    fn notice_decode(notice: Value, patch: fn(&mut ResolvedConfig)) -> String {
        let content = pairs(notice, "notice", patch).expect("a pair module");
        let start = content
            .find("export function decodeNotice")
            .expect("decode");
        let end = content[start..].find("\n}").expect("close") + start;
        content[start..end].to_owned()
    }

    fn timed() -> Value {
        json!({
            "type": "object",
            "required": ["at"],
            "properties": { "at": { "type": "string", "format": "date-time" } }
        })
    }

    #[test]
    fn a_required_property_converts_in_place() {
        let content = pairs(json!({ "Notice": timed() }), "notice", date_mode).expect("pairs");
        assert!(
            content.contains("at: decodeDateTimeDate(value.at, P0, pushPath(path, \"at\"))"),
            "{content}"
        );
        assert!(
            content.contains("at: encodeDateTimeDate(value.at, P0, pushPath(path, \"at\"))"),
            "{content}"
        );
        assert!(content.contains("export function decodeNotice(value: NoticeWire, path: ApplicationPath = []): Notice {"), "{content}");
        assert!(content.contains("export function encodeNotice(value: Notice, path: ApplicationPath = []): NoticeWire {"), "{content}");
    }

    #[test]
    fn an_optional_property_loses_its_key_from_the_base_spread() {
        let content = pairs(
            json!({
                "Notice": {
                    "type": "object",
                    "properties": { "at": { "type": "string", "format": "date-time" } }
                }
            }),
            "notice",
            date_mode,
        )
        .expect("pairs");
        assert!(content.contains("...omit(value, \"at\")"), "{content}");
        assert!(
            content.contains("...(value.at === undefined ? {} : { at: decodeDateTimeDate("),
            "{content}"
        );
    }

    #[test]
    fn a_nullable_property_guards_null_before_the_codec() {
        let content = pairs(
            json!({
                "Notice": {
                    "type": "object",
                    "required": ["at"],
                    "properties": {
                        "at": {
                            "anyOf": [
                                { "type": "string", "format": "date-time" },
                                { "type": "null" }
                            ]
                        }
                    }
                }
            }),
            "notice",
            date_mode,
        )
        .expect("pairs");
        assert!(
            content.contains("typeof value.at === \"string\" ? decodeDateTimeDate("),
            "{content}"
        );
        assert!(
            content.contains("value.at instanceof Date ? encodeDateTimeDate("),
            "{content}"
        );
    }

    #[test]
    fn a_nested_object_converts_at_its_own_path() {
        let content = pairs(
            json!({
                "Notice": {
                    "type": "object",
                    "required": ["inner"],
                    "properties": {
                        "inner": {
                            "type": "object",
                            "required": ["at"],
                            "properties": { "at": { "type": "string", "format": "date-time" } }
                        }
                    }
                }
            }),
            "notice",
            date_mode,
        )
        .expect("pairs");
        assert!(
            content.contains("pushPath(pushPath(path, \"inner\"), \"at\")"),
            "{content}"
        );
        assert!(content.contains("inner: {"), "{content}");
    }

    #[test]
    fn an_array_converts_element_wise_with_the_index_in_the_path() {
        let content = pairs(
            json!({
                "Notice": {
                    "type": "object",
                    "required": ["stamps"],
                    "properties": {
                        "stamps": {
                            "type": "array",
                            "items": { "type": "string", "format": "date-time" }
                        }
                    }
                }
            }),
            "notice",
            date_mode,
        )
        .expect("pairs");
        assert!(
            content.contains("value.stamps.map((item0, index0) => decodeDateTimeDate(item0, P0, pushPath(pushPath(path, \"stamps\"), index0)))"),
            "{content}"
        );
    }

    #[test]
    fn a_tuple_converts_its_positions_and_its_rest() {
        let content = pairs(
            json!({
                "Notice": {
                    "type": "object",
                    "required": ["pair"],
                    "properties": {
                        "pair": {
                            "type": "array",
                            "prefixItems": [
                                { "type": "string" },
                                { "type": "string", "format": "date-time" }
                            ],
                            "items": { "type": "string", "format": "date-time" }
                        }
                    }
                }
            }),
            "notice",
            date_mode,
        )
        .expect("pairs");
        assert!(content.contains("value.pair[0]"), "{content}");
        assert!(
            content.contains("decodeDateTimeDate(value.pair[1],"),
            "{content}"
        );
        assert!(content.contains("...value.pair.slice(2).map("), "{content}");
    }

    #[test]
    fn an_open_map_converts_every_entry() {
        let content = pairs(
            json!({
                "Notice": {
                    "type": "object",
                    "required": ["byId"],
                    "properties": {
                        "byId": {
                            "type": "object",
                            "additionalProperties": { "type": "string", "format": "date-time" }
                        }
                    }
                }
            }),
            "notice",
            date_mode,
        )
        .expect("pairs");
        assert!(
            content.contains("Object.fromEntries(Object.entries(value.byId).map(([key0, entry0]) => [key0, decodeDateTimeDate(entry0,"),
            "{content}"
        );
    }

    #[test]
    fn a_referenced_component_is_called_never_re_inlined() {
        let content = pairs(
            json!({
                "Inner": timed(),
                "Notice": {
                    "type": "object",
                    "required": ["inner"],
                    "properties": { "inner": { "$ref": "#/components/schemas/Inner" } }
                }
            }),
            "notice",
            date_mode,
        )
        .expect("pairs");
        assert!(
            content.contains("import { decodeInner, encodeInner } from \"./inner.js\";"),
            "{content}"
        );
        assert!(
            content.contains("inner: decodeInner(value.inner, pushPath(path, \"inner\"))"),
            "{content}"
        );
        assert!(!content.contains("decodeDateTimeDate"), "{content}");
    }

    #[test]
    fn a_recursive_component_calls_itself_and_imports_nothing() {
        let content = pairs(
            json!({
                "Notice": {
                    "type": "object",
                    "required": ["at"],
                    "properties": {
                        "at": { "type": "string", "format": "date-time" },
                        "child": { "$ref": "#/components/schemas/Notice" }
                    }
                }
            }),
            "notice",
            date_mode,
        )
        .expect("pairs");
        assert!(
            content.contains("child: decodeNotice(value.child, pushPath(path, \"child\"))"),
            "{content}"
        );
        assert!(!content.contains("from \"./notice.js\""), "{content}");
    }

    /// An `allOf` merge renders each branch's conversion — allocating its pointer — and then keeps
    /// only the merged one, so the discarded branch left a constant nothing named. That is an error
    /// in a consumer compiling generated code with `noUnusedLocals`.
    #[test]
    fn a_pointer_no_conversion_names_is_not_emitted() {
        let content = pairs(
            json!({
                "Left": {
                    "type": "object",
                    "required": ["at"],
                    "properties": { "at": { "type": "string", "format": "date-time" } }
                },
                "Notice": {
                    "allOf": [
                        { "$ref": "#/components/schemas/Left" },
                        {
                            "type": "object",
                            "required": ["at"],
                            "properties": { "at": { "type": "string", "format": "date-time" } }
                        }
                    ]
                }
            }),
            "notice",
            date_mode,
        )
        .expect("pairs");
        for index in 0..4 {
            let declared = content.contains(&format!("const P{index} = "));
            let named = content.contains(&format!("P{index}, pushPath"));
            assert_eq!(
                declared, named,
                "P{index} declared={declared} named={named}\n{content}"
            );
        }
    }

    #[test]
    fn pointer_constants_are_hoisted_in_first_seen_order_and_shared_by_every_codec() {
        let content = pairs(
            json!({
                "Notice": {
                    "type": "object",
                    "required": ["a", "b"],
                    "properties": {
                        "a": { "type": "string", "format": "date-time" },
                        "b": { "type": "string", "format": "date-time" }
                    }
                }
            }),
            "notice",
            date_mode,
        )
        .expect("pairs");
        assert!(content.contains("const P0 = { logicalSourceId: \"workspace/openapi.json\", jsonPointer: \"/components/schemas/Notice/properties/a\" };"), "{content}");
        assert!(content.contains("const P1 = { logicalSourceId: \"workspace/openapi.json\", jsonPointer: \"/components/schemas/Notice/properties/b\" };"), "{content}");
        assert!(!content.contains("P2"), "{content}");
        assert_eq!(
            content.matches("P0, pushPath(path, \"a\")").count(),
            3,
            "{content}"
        );
    }

    #[test]
    fn a_kind_dispatched_union_tests_the_wire_kind_and_the_application_shape() {
        let decode = notice_decode(
            json!({
                "Inner": timed(),
                "Notice": {
                    "type": "object",
                    "required": ["slot"],
                    "properties": {
                        "slot": {
                            "oneOf": [
                                { "type": "string" },
                                { "$ref": "#/components/schemas/Inner" }
                            ]
                        }
                    }
                }
            }),
            date_mode,
        );
        assert!(
            decode.contains("(typeof value.slot === \"object\" && value.slot !== null && !Array.isArray(value.slot)) ? decodeInner("),
            "{decode}"
        );
    }

    #[test]
    fn a_shared_union_applies_one_conversion_with_no_dispatch() {
        let decode = notice_decode(
            json!({
                "Notice": {
                    "type": "object",
                    "required": ["slot"],
                    "properties": {
                        "slot": {
                            "oneOf": [
                                {
                                    "type": "object",
                                    "required": ["at"],
                                    "properties": {
                                        "at": { "type": "string", "format": "date-time" },
                                        "left": { "type": "string" }
                                    }
                                },
                                {
                                    "type": "object",
                                    "required": ["at"],
                                    "properties": {
                                        "at": { "type": "string", "format": "date-time" },
                                        "right": { "type": "integer" }
                                    }
                                }
                            ]
                        }
                    }
                }
            }),
            date_mode,
        );
        assert!(!decode.contains(" ? "), "no dispatch at all: {decode}");
        assert!(
            decode.contains("at: decodeDateTimeDate(value.slot.at,"),
            "{decode}"
        );
    }

    #[test]
    fn a_discriminated_union_dispatches_on_the_tag_property() {
        let decode = notice_decode(
            json!({
                "Reminder": {
                    "type": "object",
                    "required": ["kind", "at"],
                    "properties": {
                        "kind": { "type": "string", "const": "reminder" },
                        "at": { "type": "string", "format": "date-time" }
                    }
                },
                "Digest": {
                    "type": "object",
                    "required": ["kind", "on"],
                    "properties": {
                        "kind": { "type": "string", "const": "digest" },
                        "on": { "type": "string", "format": "date" }
                    }
                },
                "Notice": {
                    "type": "object",
                    "required": ["slot"],
                    "properties": {
                        "slot": {
                            "oneOf": [
                                { "$ref": "#/components/schemas/Reminder" },
                                { "$ref": "#/components/schemas/Digest" }
                            ],
                            "discriminator": { "propertyName": "kind" }
                        }
                    }
                }
            }),
            temporal_mode,
        );
        assert!(
            decode.contains("value.slot.kind === \"reminder\" ? decodeReminder("),
            "{decode}"
        );
        assert!(
            decode.contains("value.slot.kind === \"digest\" ? decodeDigest("),
            "{decode}"
        );
    }

    #[test]
    fn temporal_modes_name_their_codecs_and_carry_the_lib_reference() {
        let content = pairs(
            json!({
                "Notice": {
                    "type": "object",
                    "required": ["at", "on"],
                    "properties": {
                        "at": { "type": "string", "format": "date-time" },
                        "on": { "type": "string", "format": "date" }
                    }
                }
            }),
            "notice",
            temporal_mode,
        )
        .expect("pairs");
        assert!(content.contains("decodeInstant(value.at,"), "{content}");
        assert!(content.contains("decodePlainDate(value.on,"), "{content}");
        assert!(content.contains("encodeInstant(value.at,"), "{content}");
        assert!(content.contains("encodePlainDate(value.on,"), "{content}");
        // No Temporal type is named in a pair module, so it needs no lib reference of its own.
        assert!(!content.contains("esnext.temporal"), "{content}");
    }

    #[test]
    fn a_property_that_does_not_convert_is_left_to_the_base_spread() {
        let content = pairs(
            json!({
                "Plain": { "type": "object", "properties": { "id": { "type": "string" } } },
                "Notice": {
                    "type": "object",
                    "required": ["at", "tags", "plain", "pair", "rest"],
                    "properties": {
                        "at": { "type": "string", "format": "date-time" },
                        "tags": { "type": "array", "items": { "type": "string" } },
                        "plain": { "$ref": "#/components/schemas/Plain" },
                        "pair": {
                            "type": "array",
                            "prefixItems": [{ "type": "string" }, { "type": "integer" }],
                            "items": false
                        },
                        "rest": {
                            "type": "array",
                            "prefixItems": [{ "type": "string", "format": "date-time" }],
                            "items": { "type": "integer" }
                        }
                    }
                }
            }),
            "notice",
            date_mode,
        )
        .expect("pairs");
        for absent in ["tags:", "plain:", "pair:"] {
            assert!(
                !content.contains(absent),
                "{absent} should ride the spread: {content}"
            );
        }
        assert!(content.contains("...value.rest.slice(1)"), "{content}");
        assert!(
            !content.contains("...value.rest.slice(1).map("),
            "{content}"
        );
    }

    #[test]
    fn an_all_of_composes_its_branches_conversions() {
        let content = pairs(
            json!({
                "Base": {
                    "type": "object",
                    "required": ["at"],
                    "properties": { "at": { "type": "string", "format": "date-time" } }
                },
                "Notice": {
                    "allOf": [
                        { "$ref": "#/components/schemas/Base" },
                        {
                            "type": "object",
                            "required": ["on"],
                            "properties": { "on": { "type": "string", "format": "date-time" } }
                        },
                        { "type": "object", "properties": { "id": { "type": "string" } } }
                    ]
                }
            }),
            "notice",
            date_mode,
        )
        .expect("pairs");
        // The referenced branch contributes its property the way the inline branches contribute
        // theirs, so every key of the merge is written once, by the part that converts it.
        assert!(!content.contains("decodeBase("), "{content}");
        assert!(
            content.contains("at: decodeDateTimeDate(value.at,"),
            "{content}"
        );
        assert!(
            content.contains("on: decodeDateTimeDate(value.on,"),
            "{content}"
        );
    }

    #[test]
    fn two_referenced_branches_do_not_revert_each_other() {
        let content = pairs(
            json!({
                "Left": {
                    "type": "object",
                    "properties": { "leftAt": { "type": "string", "format": "date-time" } }
                },
                "Right": {
                    "type": "object",
                    "properties": { "rightAt": { "type": "string", "format": "date-time" } }
                },
                "Notice": {
                    "allOf": [
                        { "$ref": "#/components/schemas/Left" },
                        { "$ref": "#/components/schemas/Right" }
                    ]
                }
            }),
            "notice",
            date_mode,
        )
        .expect("pairs");
        // As two calls this read `{ ...value, ...decodeLeft(value), ...decodeRight(value) }`, and
        // the second call's own spread of `value` wrote the first's converted key back as the wire
        // string it had started as.
        assert!(!content.contains("decodeLeft("), "{content}");
        assert!(!content.contains("decodeRight("), "{content}");
        for name in ["leftAt", "rightAt"] {
            assert!(
                content.contains(&format!(
                    "...(value.{name} === undefined ? {{}} : {{ {name}: decodeDateTimeDate(value.{name},"
                )),
                "{content}"
            );
        }
        // Both wire keys leave the base spread, or each would survive beside its converted twin as
        // `Date | string`.
        assert!(
            content.contains("...omit(omit(value, \"leftAt\"), \"rightAt\"),"),
            "{content}"
        );
    }

    #[test]
    fn a_referenced_branchs_property_is_inlined_at_the_position_being_rendered() {
        let content = pairs(
            json!({
                "Left": {
                    "type": "object",
                    "properties": {
                        "seenAt": { "type": "string", "format": "date-time", "readOnly": true },
                        "sentAt": { "type": "string", "format": "date-time" }
                    }
                },
                "Notice": {
                    "allOf": [
                        { "$ref": "#/components/schemas/Left" },
                        { "type": "object", "properties": { "id": { "type": "string" } } }
                    ]
                }
            }),
            "notice",
            date_mode,
        )
        .expect("pairs");
        // A read-only property is not a member of the request surface, so the request encoder must
        // not convert it — the inline reads the referenced properties at the position being
        // rendered, exactly as the referenced component's own codec for that position would.
        let encode = content
            .split_once("export function encodeNoticeRequest")
            .expect("the request encoder")
            .1;
        assert!(!encode.contains("seenAt"), "{content}");
        assert!(encode.contains("sentAt: encodeDateTimeDate"), "{content}");
        assert!(content.contains("seenAt: decodeDateTimeDate"), "{content}");
    }

    #[test]
    fn a_sibling_codec_sharing_a_kernel_name_keeps_its_own_binding() {
        let content = pairs(
            json!({
                "Instant": {
                    "type": "object",
                    "properties": { "deep": { "type": "string", "format": "date-time" } }
                },
                "Notice": {
                    "type": "object",
                    "properties": {
                        "own": { "type": "string", "format": "date-time" },
                        "nested": { "$ref": "#/components/schemas/Instant" }
                    }
                }
            }),
            "notice",
            |config| config.types.date_time = DateTimeRepresentation::Temporal,
        )
        .expect("pairs");
        // A component called `Instant` gives this module a sibling `decodeInstant` while the kernel
        // exports one too. The kernel yields; the sibling keeps its name. Running both through one
        // alias map handed them the same binding, and the module declared one identifier twice.
        assert!(
            content.contains("import { decodeInstant as decodeInstantBody, encodeInstant as encodeInstantBody, omit, pushPath } from \"../runtime.js\";"),
            "{content}"
        );
        assert!(
            content.contains("import { decodeInstant, encodeInstant } from \"./instant.js\";"),
            "{content}"
        );
        assert!(
            content.contains("own: decodeInstantBody(value.own,"),
            "{content}"
        );
        assert!(
            content.contains("nested: decodeInstant(value.nested,"),
            "{content}"
        );
    }

    #[test]
    fn the_branch_that_requires_a_shared_property_is_the_one_that_writes_it() {
        for loose_first in [true, false] {
            let loose = json!({
                "type": "object",
                "properties": { "at": { "type": "string", "format": "date-time" } }
            });
            let strict = json!({
                "type": "object",
                "required": ["at"],
                "properties": { "at": { "type": "string", "format": "date-time" } }
            });
            let branches = if loose_first {
                json!([loose, strict])
            } else {
                json!([strict, loose])
            };
            let content = pairs(
                json!({ "Notice": { "allOf": branches } }),
                "notice",
                date_mode,
            )
            .expect("pairs");
            // The merged member is required either way, and only the unconditional assignment
            // satisfies it — the conditional spread yields `at?: Date` and assigns to neither
            // surface. Which branch is written first must not decide it.
            assert!(
                content.contains("at: decodeDateTimeDate(value.at,"),
                "loose_first={loose_first}: {content}"
            );
            assert!(
                !content.contains("value.at === undefined"),
                "loose_first={loose_first}: {content}"
            );
        }
    }

    #[test]
    fn a_component_reached_by_two_branches_is_inlined_once() {
        let content = pairs(
            json!({
                "Base": {
                    "type": "object",
                    "properties": { "at": { "type": "string", "format": "date-time" } }
                },
                "Notice": {
                    "allOf": [
                        { "$ref": "#/components/schemas/Base" },
                        { "$ref": "#/components/schemas/Base" }
                    ]
                }
            }),
            "notice",
            date_mode,
        )
        .expect("pairs");
        // Walking the same target once per path is what makes a deep reference graph exponential:
        // two branches per level doubles the work at every level, for parts the merge discards.
        assert_eq!(
            content.matches("at: decodeDateTimeDate(value.at,").count(),
            1
        );
        assert_eq!(content.matches("...omit(value, \"at\"),").count(), 3);
    }

    #[test]
    fn a_branch_referring_back_to_the_schema_being_merged_keeps_its_call() {
        let content = pairs(
            json!({
                "Notice": {
                    "allOf": [
                        { "type": "object", "properties": { "at": { "type": "string", "format": "date-time" } } },
                        { "$ref": "#/components/schemas/Notice" }
                    ]
                }
            }),
            "notice",
            date_mode,
        )
        .expect("pairs");
        // Inlining a branch that names the schema being merged would never terminate. The call is
        // where that recursion belongs, so the cycle falls back to it.
        assert!(
            content.contains("...decodeNotice(value, path)"),
            "{content}"
        );
    }

    #[test]
    fn branches_and_maps_that_do_not_convert_add_nothing() {
        let content = pairs(
            json!({
                "Plain": { "type": "object", "properties": { "id": { "type": "string" } } },
                "Notice": {
                    "allOf": [
                        { "$ref": "#/components/schemas/Plain" },
                        {
                            "type": "object",
                            "required": ["at", "labels"],
                            "properties": {
                                "at": { "type": "string", "format": "date-time" },
                                "labels": {
                                    "type": "object",
                                    "additionalProperties": { "type": "string" }
                                }
                            }
                        }
                    ]
                }
            }),
            "notice",
            date_mode,
        )
        .expect("pairs");
        assert!(
            content.contains("at: decodeDateTimeDate(value.at,"),
            "{content}"
        );
        assert!(!content.contains("decodePlain"), "{content}");
        assert!(!content.contains("labels:"), "{content}");
        assert!(!content.contains("Object.fromEntries"), "{content}");
    }

    #[test]
    fn a_nested_all_of_flattens_into_one_object() {
        let content = pairs(
            json!({
                "Notice": {
                    "allOf": [
                        {
                            "allOf": [
                                {
                                    "type": "object",
                                    "required": ["at"],
                                    "properties": {
                                        "at": { "type": "string", "format": "date-time" }
                                    }
                                }
                            ]
                        },
                        {
                            "type": "object",
                            "required": ["on"],
                            "properties": { "on": { "type": "string", "format": "date-time" } }
                        }
                    ]
                }
            }),
            "notice",
            date_mode,
        )
        .expect("pairs");
        assert!(
            content.contains("at: decodeDateTimeDate(value.at,"),
            "{content}"
        );
        assert!(
            content.contains("on: decodeDateTimeDate(value.on,"),
            "{content}"
        );
        assert_eq!(
            content.matches("...value,").count(),
            3,
            "one spread per codec: {content}"
        );
    }

    #[test]
    fn a_union_whose_converting_branches_all_drop_out_stays_identity() {
        // Both branches are objects whose only date is writeOnly, so the response position converts
        // nothing at all even though the component reaches a transform through the request position.
        let content = pairs(
            json!({
                "Notice": {
                    "type": "object",
                    "required": ["slot"],
                    "properties": {
                        "slot": {
                            "oneOf": [
                                {
                                    "type": "object",
                                    "required": ["at"],
                                    "properties": {
                                        "at": {
                                            "type": "string",
                                            "format": "date-time",
                                            "writeOnly": true
                                        }
                                    }
                                },
                                { "type": "integer" }
                            ]
                        }
                    }
                }
            }),
            "notice",
            date_mode,
        )
        .expect("pairs");
        assert!(
            content.contains("export function decodeNoticeResponse(value: NoticeResponseWire, path: ApplicationPath = []): NoticeResponse {\n  return value;\n}"),
            "{content}"
        );
    }

    #[test]
    fn a_three_zero_nullable_site_guards_null_before_the_codec() {
        let (files, _diagnostics, _has_errors) = compile_document(
            json!({
                "openapi": "3.0.3",
                "info": { "title": "t", "version": "1" },
                "paths": {
                    "/notices": {
                        "get": {
                            "operationId": "listNotices",
                            "responses": {
                                "200": {
                                    "description": "ok",
                                    "content": {
                                        "application/json": {
                                            "schema": { "$ref": "#/components/schemas/Notice" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                },
                "components": {
                    "schemas": {
                        "Notice": {
                            "type": "object",
                            "required": ["at"],
                            "properties": {
                                "at": {
                                    "type": "string",
                                    "format": "date-time",
                                    "nullable": true
                                }
                            }
                        }
                    }
                }
            }),
            date_mode,
        );
        let content = files
            .into_iter()
            .find(|file| file.relative_path == "client/transform/components/notice.ts")
            .expect("pairs")
            .content;
        assert!(
            content.contains("at: value.at === null ? null : decodeDateTimeDate(value.at,"),
            "{content}"
        );
    }

    #[test]
    fn a_temporal_union_tests_the_runtime_object_when_encoding() {
        let content = pairs(
            json!({
                "Notice": {
                    "type": "object",
                    "required": ["at", "on"],
                    "properties": {
                        "at": {
                            "oneOf": [
                                { "type": "string", "format": "date-time" },
                                { "type": "integer" }
                            ]
                        },
                        "on": {
                            "oneOf": [
                                { "type": "string", "format": "date" },
                                { "type": "integer" }
                            ]
                        }
                    }
                }
            }),
            "notice",
            temporal_mode,
        )
        .expect("pairs");
        assert!(
            content.contains("isInstant(value.at) ? encodeInstant("),
            "{content}"
        );
        assert!(
            content.contains("isPlainDate(value.on) ? encodePlainDate("),
            "{content}"
        );
        assert!(content.contains("import { decodeInstant, decodePlainDate, encodeInstant, encodePlainDate, isInstant, isPlainDate, pushPath }"), "{content}");
    }

    #[test]
    fn a_union_of_an_array_and_a_nullable_object_tests_both_kinds() {
        let content = pairs(
            json!({
                "Inner": timed(),
                "Notice": {
                    "type": "object",
                    "required": ["slot"],
                    "properties": {
                        "slot": {
                            "oneOf": [
                                {
                                    "type": "array",
                                    "items": { "$ref": "#/components/schemas/Inner" }
                                },
                                { "type": "integer" }
                            ]
                        }
                    }
                }
            }),
            "notice",
            date_mode,
        )
        .expect("pairs");
        assert!(
            content.contains("Array.isArray(value.slot) ? value.slot.map("),
            "{content}"
        );
    }

    #[test]
    fn a_nullable_converting_branch_tests_null_alongside_its_own_kind() {
        let (files, _diagnostics, _has_errors) = compile_document(
            json!({
                "openapi": "3.0.3",
                "info": { "title": "t", "version": "1" },
                "paths": {
                    "/notices": {
                        "get": {
                            "operationId": "listNotices",
                            "responses": {
                                "200": {
                                    "description": "ok",
                                    "content": {
                                        "application/json": {
                                            "schema": { "$ref": "#/components/schemas/Notice" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                },
                "components": {
                    "schemas": {
                        "Notice": {
                            "type": "object",
                            "required": ["slot"],
                            "properties": {
                                "slot": {
                                    "oneOf": [
                                        {
                                            "type": "object",
                                            "nullable": true,
                                            "required": ["at"],
                                            "properties": {
                                                "at": { "type": "string", "format": "date-time" }
                                            }
                                        },
                                        { "type": "integer" }
                                    ]
                                }
                            }
                        }
                    }
                }
            }),
            date_mode,
        );
        let content = files
            .into_iter()
            .find(|file| file.relative_path == "client/transform/components/notice.ts")
            .expect("pairs")
            .content;
        assert!(
            content.contains("value.slot === null || (typeof value.slot === \"object\""),
            "{content}"
        );
    }

    #[test]
    fn a_property_key_needing_quotes_is_accessed_by_index() {
        let content = pairs(
            json!({
                "Notice": {
                    "type": "object",
                    "required": ["born-at"],
                    "properties": { "born-at": { "type": "string", "format": "date-time" } }
                }
            }),
            "notice",
            date_mode,
        )
        .expect("pairs");
        assert!(
            content.contains("\"born-at\": decodeDateTimeDate(value[\"born-at\"], P0, pushPath(path, \"born-at\"))"),
            "{content}"
        );
    }

    #[test]
    fn an_unallocatable_component_emits_no_pair_module() {
        // "CON" is a Windows reserved device name, so no file base is allocated for it and the run
        // already carries the OASTS4001 refusal — the pair emitter must skip it rather than panic.
        let (files, diagnostics, has_errors) = compile_document(
            notice_document(json!({ "CON": timed(), "Notice": timed() })),
            date_mode,
        );
        assert!(has_errors, "{diagnostics:#?}");
        assert!(
            diagnostics.iter().any(|d| d.code == "OASTS4001"),
            "{diagnostics:#?}"
        );
        assert!(!files.iter().any(|file| {
            file.relative_path
                .starts_with("client/transform/components/con")
        }));
    }

    #[test]
    fn a_component_reaching_no_transform_emits_no_pair_module() {
        assert!(
            pairs(
                json!({
                    "Notice": { "type": "object", "properties": { "id": { "type": "string" } } }
                }),
                "notice",
                date_mode,
            )
            .is_none()
        );
    }

    #[test]
    fn string_mode_emits_no_pair_module() {
        assert!(pairs(json!({ "Notice": timed() }), "notice", |_| {}).is_none());
    }

    #[test]
    fn a_position_split_component_emits_a_pair_per_position() {
        let content = pairs(
            json!({
                "Notice": {
                    "type": "object",
                    "required": ["at", "id", "secret"],
                    "properties": {
                        "at": { "type": "string", "format": "date-time" },
                        "id": { "type": "string", "readOnly": true },
                        "secret": { "type": "string", "writeOnly": true }
                    }
                }
            }),
            "notice",
            date_mode,
        )
        .expect("pairs");
        for name in [
            "decodeNotice",
            "encodeNotice",
            "decodeNoticeRequest",
            "encodeNoticeRequest",
            "decodeNoticeResponse",
            "encodeNoticeResponse",
        ] {
            assert!(
                content.contains(&format!("export function {name}(")),
                "{name}: {content}"
            );
        }
    }
}

#[cfg(test)]
mod operation_pair_tests {
    use serde_json::{Value, json};

    use super::tests::compile_document;
    use crate::config::{DateTimeRepresentation, IntegerRepresentation, ResolvedConfig};
    use crate::emit::GeneratedFile;

    fn date_mode(config: &mut ResolvedConfig) {
        config.types.date_time = DateTimeRepresentation::Date;
    }

    fn bigint_mode(config: &mut ResolvedConfig) {
        config.types.integer = IntegerRepresentation::Bigint;
    }

    fn date_and_bigint_mode(config: &mut ResolvedConfig) {
        date_mode(config);
        bigint_mode(config);
    }

    fn operation_document(operation: Value, schemas: Value) -> Value {
        json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": { "/events": { "post": operation } },
            "components": { "schemas": schemas }
        })
    }

    fn operation_module<'files>(files: &'files [GeneratedFile], base: &str) -> Option<&'files str> {
        files
            .iter()
            .find(|file| file.relative_path == format!("client/transform/operations/{base}.ts"))
            .map(|file| file.content.as_str())
    }

    fn operation_types<'files>(files: &'files [GeneratedFile], base: &str) -> &'files str {
        files
            .iter()
            .find(|file| file.relative_path == format!("types/operations/{base}.ts"))
            .map(|file| file.content.as_str())
            .expect("operation types")
    }

    fn client_operation<'files>(files: &'files [GeneratedFile], base: &str) -> &'files str {
        files
            .iter()
            .find(|file| file.relative_path == format!("client/operations/{base}.ts"))
            .map(|file| file.content.as_str())
            .expect("client operation")
    }

    /// The messages an emission refused for a position no single codec is keyed on.
    fn refused(diagnostics: &[crate::diag::Diagnostic]) -> Vec<&str> {
        diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == "OASTS4302")
            .map(|diagnostic| diagnostic.message.as_str())
            .collect()
    }

    fn event_schema() -> Value {
        json!({
            "Event": {
                "type": "object",
                "required": ["at"],
                "properties": { "at": { "type": "string", "format": "date-time" } }
            }
        })
    }

    #[test]
    fn a_converting_form_body_emits_a_field_encoder() {
        let (files, diagnostics, has_errors) = compile_document(
            operation_document(
                json!({
                    "operationId": "submitEventForm",
                    "requestBody": {
                        "required": true,
                        "content": {
                            "application/x-www-form-urlencoded": {
                                "schema": {
                                    "type": "object",
                                    "required": ["at"],
                                    "properties": {
                                        "at": { "type": "string", "format": "date-time" },
                                        "label": { "type": "string" }
                                    }
                                }
                            }
                        }
                    },
                    "responses": { "204": { "description": "ok" } }
                }),
                json!({}),
            ),
            date_mode,
        );

        assert!(!has_errors, "{diagnostics:#?}");
        assert!(refused(&diagnostics).is_empty(), "{diagnostics:#?}");
        let content = operation_module(&files, "submiteventform").expect("operation codec");
        assert!(
            content.contains("at: encodeDateTimeDate(value.body.at"),
            "{content}"
        );
        assert!(!content.contains("value.body.label"), "{content}");
    }

    #[test]
    fn a_converting_multipart_body_emits_the_exact_field_key() {
        let (files, diagnostics, has_errors) = compile_document(
            operation_document(
                json!({
                    "operationId": "uploadEvent",
                    "requestBody": {
                        "required": true,
                        "content": {
                            "multipart/form-data": {
                                "schema": {
                                    "type": "object",
                                    "required": ["happened-at", "count"],
                                    "properties": {
                                        "happened-at": {
                                            "type": "string",
                                            "format": "date-time"
                                        },
                                        "count": { "type": "integer", "format": "int64" },
                                        "label": { "type": "string" }
                                    }
                                },
                                "encoding": {
                                    "count": { "contentType": "application/json" }
                                }
                            }
                        }
                    },
                    "responses": { "204": { "description": "ok" } }
                }),
                json!({}),
            ),
            date_and_bigint_mode,
        );

        assert!(!has_errors, "{diagnostics:#?}");
        assert!(refused(&diagnostics).is_empty(), "{diagnostics:#?}");
        let content = operation_module(&files, "uploadevent").expect("operation codec");
        assert!(
            content.contains("\"happened-at\": encodeDateTimeDate(value.body[\"happened-at\"]"),
            "{content}"
        );
        assert!(
            content.contains("count: encodeInt64(value.body.count"),
            "{content}"
        );
        assert!(!content.contains("value.body.label"), "{content}");
    }

    #[test]
    fn a_repeated_wrapped_multipart_field_transforms_each_wrapper_body() {
        let (files, diagnostics, has_errors) = compile_document(
            operation_document(
                json!({
                    "operationId": "uploadDates",
                    "requestBody": {
                        "required": true,
                        "content": {
                            "multipart/form-data": {
                                "schema": {
                                    "type": "object",
                                    "required": ["dates"],
                                    "properties": {
                                        "dates": {
                                            "type": "array",
                                            "items": {
                                                "type": "string",
                                                "format": "date-time"
                                            }
                                        }
                                    }
                                },
                                "encoding": {
                                    "dates": {
                                        "contentType": "application/json, application/cbor"
                                    }
                                }
                            }
                        }
                    },
                    "responses": { "204": { "description": "ok" } }
                }),
                json!({}),
            ),
            date_mode,
        );

        assert!(!has_errors, "{diagnostics:#?}");
        assert!(refused(&diagnostics).is_empty(), "{diagnostics:#?}");
        let content = operation_module(&files, "uploaddates").expect("operation codec");
        assert!(
            content.contains("dates: value.body.dates.map((item0, index0) => ({"),
            "{content}"
        );
        assert!(
            content.contains("body: encodeDateTimeDate(item0.body"),
            "{content}"
        );
    }

    #[test]
    fn a_bigint_urlencoded_field_mixing_json_and_text_is_refused() {
        // A urlencoded field has no codec of its own, so a `bigint` under its JSON media would reach `JSON.stringify` unconverted; a multipart part's own codec converts it instead (`slot_codec_tests`).
        let (_files, diagnostics, has_errors) = compile_document(
            operation_document(
                json!({
                    "operationId": "submitMixedCounter",
                    "requestBody": {
                        "required": true,
                        "content": {
                            "application/x-www-form-urlencoded": {
                                "schema": {
                                    "type": "object",
                                    "required": ["id"],
                                    "properties": {
                                        "id": { "type": "integer", "format": "int64" }
                                    }
                                },
                                "encoding": {
                                    "id": { "contentType": "application/json, text/plain" }
                                }
                            }
                        }
                    },
                    "responses": { "204": { "description": "ok" } }
                }),
                json!({}),
            ),
            date_and_bigint_mode,
        );

        assert!(has_errors, "{diagnostics:#?}");
        assert_eq!(
            refused(&diagnostics),
            [
                "form field 'id' mixes JSON and non-JSON media while its schema applies an int64 transform, so no single field encoder can preserve both payloads; split the field media, or set the integer representation back to number"
            ],
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn a_bigint_part_sent_by_its_value_is_refused_where_it_also_reaches_a_date_time() {
        // The part's own codec converts only its int64 values, while the operation encoder converts its date/time values whatever its media, so the JSON payload would carry an unconverted `bigint`.
        let (_files, diagnostics, has_errors) = compile_document(
            operation_document(
                json!({
                    "operationId": "submitMixedCounter",
                    "requestBody": {
                        "required": true,
                        "content": {
                            "multipart/form-data": {
                                "schema": {
                                    "type": "object",
                                    "properties": {
                                        "id": { "anyOf": [
                                            { "type": "integer", "format": "int64" },
                                            { "type": "object", "properties": { "a": { "type": "string", "format": "date-time" } } }
                                        ] }
                                    }
                                }
                            }
                        }
                    },
                    "responses": { "204": { "description": "ok" } }
                }),
                json!({}),
            ),
            date_and_bigint_mode,
        );

        assert!(has_errors, "{diagnostics:#?}");
        assert_eq!(
            refused(&diagnostics),
            [
                "form field 'id' mixes JSON and non-JSON media while its schema applies a date/time transform, which the codec of its JSON payload does not carry through; split the field media, or set the representation back to string"
            ],
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn a_bigint_part_listing_only_text_media_gets_a_part_codec_once_application_json_joins_them() {
        let (files, diagnostics, has_errors) = compile_document(
            operation_document(
                json!({
                    "operationId": "submitListedCounter",
                    "requestBody": {
                        "required": true,
                        "content": {
                            "multipart/form-data": {
                                "schema": {
                                    "type": "object",
                                    "properties": {
                                        "id": { "anyOf": [
                                            { "type": "integer", "format": "int64" },
                                            { "type": "object", "properties": { "a": { "type": "string" } } }
                                        ] }
                                    }
                                },
                                "encoding": { "id": { "contentType": "text/plain, text/csv" } }
                            }
                        }
                    },
                    "responses": { "204": { "description": "ok" } }
                }),
                json!({}),
            ),
            date_and_bigint_mode,
        );

        assert!(!has_errors, "{diagnostics:#?}");
        assert!(refused(&diagnostics).is_empty(), "{diagnostics:#?}");
        let client = client_operation(&files, "submitlistedcounter");
        assert!(
            client.contains(", encode: encodeSubmitListedCounterInputPart0 },\n"),
            "{client}"
        );
    }

    #[test]
    fn a_bigint_sse_event_emits_its_decoder_and_reviver() {
        let (files, diagnostics, has_errors) = compile_document(
            operation_document(
                json!({
                    "operationId": "watchCounters",
                    "responses": {
                        "200": {
                            "description": "events",
                            "content": {
                                "text/event-stream": {
                                    "schema": {
                                        "type": "object",
                                        "required": ["id"],
                                        "properties": {
                                            "id": { "type": "integer", "format": "int64" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }),
                json!({}),
            ),
            bigint_mode,
        );

        assert!(!has_errors, "{diagnostics:#?}");
        assert!(refused(&diagnostics).is_empty(), "{diagnostics:#?}");
        let codecs = operation_module(&files, "watchcounters").expect("operation codecs");
        for codec in [
            "export function decodeWatchCountersResponse200Event(value: WatchCountersResponse200EventWire, path: ApplicationPath = []): WatchCountersResponse200Event {",
            "export function reviveWatchCountersResponse200Event(value: WatchCountersResponse200EventWire, lossless: unknown, path: ApplicationPath = []): WatchCountersResponse200EventWire {",
        ] {
            assert!(codecs.contains(codec), "{codecs}");
        }
    }

    #[test]
    fn a_discriminated_request_body_dispatches_only_to_the_converting_arm() {
        let (files, diagnostics, has_errors) = compile_document(
            operation_document(
                json!({
                    "operationId": "submitEvent",
                    "requestBody": {
                        "required": true,
                        "content": {
                            "application/json": {
                                "schema": { "$ref": "#/components/schemas/Event" }
                            },
                            "application/vnd.label+json": {
                                "schema": {
                                    "type": "object",
                                    "required": ["label"],
                                    "properties": { "label": { "type": "string" } }
                                }
                            }
                        }
                    },
                    "responses": { "204": { "description": "ok" } }
                }),
                event_schema(),
            ),
            date_mode,
        );

        assert!(!has_errors, "{diagnostics:#?}");
        assert!(refused(&diagnostics).is_empty(), "{diagnostics:#?}");
        let content = operation_module(&files, "submitevent").expect("operation codec");
        assert!(
            content.contains("value.body.contentType === \"application/json\""),
            "{content}"
        );
        assert!(
            content.contains("body: encodeEvent(value.body.body"),
            "{content}"
        );
        assert!(
            !content.contains("value.body.contentType === \"application/vnd.label+json\""),
            "{content}"
        );

        let client = client_operation(&files, "submitevent");
        assert!(
            client.contains("contentType: \"application/json\""),
            "{client}"
        );
        assert!(
            client.contains("contentType: \"application/vnd.label+json\""),
            "{client}"
        );
    }

    #[test]
    fn a_transforming_request_body_mixed_with_a_media_range_is_refused() {
        let (_files, diagnostics, has_errors) = compile_document(
            operation_document(
                json!({
                    "operationId": "submitRangedEvent",
                    "requestBody": {
                        "required": true,
                        "content": {
                            "application/json": {
                                "schema": { "$ref": "#/components/schemas/Event" }
                            },
                            "text/*": { "schema": { "type": "string" } }
                        }
                    },
                    "responses": { "204": { "description": "ok" } }
                }),
                event_schema(),
            ),
            date_mode,
        );

        assert!(has_errors, "{diagnostics:#?}");
        assert_eq!(
            refused(&diagnostics),
            [
                "a content-type-discriminated request body mixes media ranges with multiple arms, so its string contentType cannot select one date/time conversion; use concrete media types, or set the representation back to string"
            ],
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn concrete_request_body_arms_encode_their_rendered_input_shapes() {
        let (files, diagnostics, has_errors) = compile_document(
            operation_document(
                json!({
                    "operationId": "submitFlexibleEvent",
                    "requestBody": {
                        "required": true,
                        "content": {
                            "application/json": {},
                            "application/octet-stream": {},
                            "application/problem+json": {
                                "schema": { "$ref": "#/components/schemas/Problem" }
                            },
                            "application/x-www-form-urlencoded": {
                                "schema": {
                                    "type": "object",
                                    "required": ["label"],
                                    "properties": { "label": { "type": "string" } }
                                }
                            },
                            "multipart/form-data": {
                                "schema": {
                                    "type": "object",
                                    "required": ["archive", "occurredAt"],
                                    "properties": {
                                        "archive": {},
                                        "occurredAt": {
                                            "type": "string",
                                            "format": "date-time"
                                        }
                                    }
                                },
                                "encoding": {
                                    "occurredAt": { "contentType": "text/plain, text/*" }
                                }
                            },
                            "text/plain": { "schema": { "type": "string" } }
                        }
                    },
                    "responses": { "204": { "description": "ok" } }
                }),
                json!({
                    "Problem": {
                        "type": "object",
                        "properties": { "detail": { "type": "string" } }
                    }
                }),
            ),
            date_mode,
        );

        assert!(!has_errors, "{diagnostics:#?}");
        assert!(refused(&diagnostics).is_empty(), "{diagnostics:#?}");
        let content = operation_module(&files, "submitflexibleevent").expect("operation codec");
        assert!(
            content.contains("value.body.contentType === \"multipart/form-data\""),
            "{content}"
        );
        assert!(
            content.contains("encodeDateTimeDate(value.body.body.occurredAt.body"),
            "{content}"
        );
        assert!(!content.contains("value.body.body.archive"), "{content}");

        let client = client_operation(&files, "submitflexibleevent");
        assert!(
            client.contains("contentType: \"application/json\"; body: unknown"),
            "{client}"
        );
        assert!(client.contains("body: Problem"), "{client}");
        assert!(client.contains("archive: Blob | File"), "{client}");
        assert!(
            client.contains("occurredAt: { body: Date; contentType: string }"),
            "{client}"
        );
    }

    #[test]
    fn a_converting_discriminated_response_entry_narrows_by_content_type() {
        let (files, diagnostics, has_errors) = compile_document(
            operation_document(
                json!({
                    "operationId": "readEvent",
                    "responses": {
                        "200": {
                            "description": "ok",
                            "content": {
                                "application/json": {
                                    "schema": { "$ref": "#/components/schemas/Event" }
                                },
                                "application/vnd.api+json": {
                                    "schema": { "$ref": "#/components/schemas/Event" }
                                }
                            }
                        }
                    }
                }),
                event_schema(),
            ),
            date_mode,
        );

        assert!(!has_errors, "{diagnostics:#?}");
        assert!(refused(&diagnostics).is_empty(), "{diagnostics:#?}");
        // One pair per declared entry, named in the module whose arms carry it.
        let client = client_operation(&files, "readevent");
        for name in [
            "ReadEventResponse200ApplicationJson",
            "ReadEventResponse200ApplicationVndApiJson",
        ] {
            assert!(
                client.contains(&format!("export type {name} = ")),
                "{client}"
            );
            assert!(
                client.contains(&format!("export type {name}Wire = ")),
                "{client}"
            );
        }
        // The discriminant selects the codec, so the value each one reads and returns is the arm's
        // own payload rather than the branch's union of them.
        assert!(
            client.contains(
                "  if (result.outcome === 200 && result.contentType === \"application/json\") {\n"
            ),
            "{client}"
        );
        assert!(
            client.contains(
                "      return { ...result, data: decodeReadEventResponse200ApplicationJson(result.data) };\n"
            ),
            "{client}"
        );
        assert!(client.contains("ReadEventResultWire"), "{client}");
        let codecs = operation_module(&files, "readevent").expect("operation codec");
        assert!(
            codecs.contains("export function decodeReadEventResponse200ApplicationVndApiJson(value: ReadEventResponse200ApplicationVndApiJsonWire, path: ApplicationPath = []): ReadEventResponse200ApplicationVndApiJson"),
            "{codecs}"
        );
        // The pairs are the client module's declarations, so that is where the codec imports them.
        assert!(
            codecs.contains("from \"../../operations/readevent.js\""),
            "{codecs}"
        );
    }

    #[test]
    fn a_discriminated_response_whose_entries_all_keep_their_wire_form_binds_no_codec() {
        let (files, diagnostics, has_errors) = compile_document(
            operation_document(
                json!({
                    "operationId": "readPlainEvent",
                    "responses": {
                        "200": {
                            "description": "ok",
                            "content": {
                                "application/json": {
                                    "schema": {
                                        "type": "object",
                                        "properties": { "id": { "type": "string" } }
                                    }
                                },
                                "text/plain": { "schema": { "type": "string" } }
                            }
                        }
                    }
                }),
                event_schema(),
            ),
            date_mode,
        );

        assert!(!has_errors, "{diagnostics:#?}");
        let client = client_operation(&files, "readplainevent");
        // Nothing converts, so the branch declares one surface and names no pair.
        assert!(!client.contains("ReadPlainEventResultWire"), "{client}");
        assert!(
            !client.contains("decodeReadPlainEventResponse200"),
            "{client}"
        );
        assert!(
            !client.contains("export type ReadPlainEventResponse200ApplicationJson"),
            "{client}"
        );
    }

    #[test]
    fn a_converting_multipart_response_part_is_refused_with_its_own_reason() {
        let (_files, diagnostics, has_errors) = compile_document(
            operation_document(
                json!({
                    "operationId": "downloadEvent",
                    "responses": {
                        "200": {
                            "description": "ok",
                            "content": {
                                "multipart/form-data": {
                                    "schema": {
                                        "type": "object",
                                        "additionalProperties": false,
                                        "properties": {
                                            "event": { "$ref": "#/components/schemas/Event" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }),
                event_schema(),
            ),
            date_mode,
        );

        assert!(has_errors, "{diagnostics:#?}");
        assert_eq!(
            refused(&diagnostics),
            [
                "response '200' entry 'multipart/form-data' applies a date/time transform, but its payload is the object its parts decode to rather than the shape its schema renders, and no emitted codec converts that object; set the representation back to string"
            ],
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn a_converting_part_of_a_response_decoded_by_position_is_refused() {
        let response = |items: Value| {
            json!({
                "openapi": "3.2.0",
                "info": { "title": "t", "version": "1" },
                "paths": { "/parts": { "get": {
                    "operationId": "readParts",
                    "responses": { "200": { "description": "ok", "content": { "multipart/mixed": {
                        "schema": { "type": "array", "prefixItems": [{ "type": "string" }], "items": items },
                        "itemEncoding": { "contentType": "application/json" }
                    } } } }
                } } }
            })
        };
        let (_files, diagnostics, has_errors) = compile_document(
            response(json!({ "type": "object", "properties": {
                "at": { "type": "string", "format": "date-time" },
                "count": { "type": "integer", "format": "int64" }
            } })),
            |config| {
                config.types.date_time = DateTimeRepresentation::Date;
                config.types.integer = IntegerRepresentation::Bigint;
            },
        );
        assert!(has_errors, "{diagnostics:#?}");
        assert_eq!(
            refused(&diagnostics),
            [
                "response '200' entry 'multipart/mixed' applies a date/time transform, but its payload is the array its parts decode to rather than the shape its schema renders, and no emitted codec converts that array; set the representation back to string"
            ],
            "{diagnostics:#?}"
        );
        // A part decoded to bytes never reaches its schema, so it converts nothing.
        let (_files, diagnostics, _) = compile_document(
            json!({
                "openapi": "3.2.0",
                "info": { "title": "t", "version": "1" },
                "paths": { "/parts": { "get": {
                    "operationId": "readParts",
                    "responses": { "200": { "description": "ok", "content": { "multipart/mixed": {
                        "schema": { "type": "array", "prefixItems": [{ "anyOf": [{ "type": "string", "format": "date-time" }, {}] }] },
                        "prefixEncoding": [{ "contentType": "image/png" }]
                    } } } }
                } } }
            }),
            date_mode,
        );
        assert_eq!(
            refused(&diagnostics),
            Vec::<String>::new(),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn a_converting_slot_of_an_array_modelled_form_data_or_nested_response_is_refused() {
        let response = |media: &str, schema: Value, encoding: Value| {
            json!({
                "openapi": "3.2.0",
                "info": { "title": "t", "version": "1" },
                "paths": { "/parts": { "get": {
                    "operationId": "readParts",
                    "responses": { "200": { "description": "ok", "content": { media: {
                        "schema": schema,
                        "prefixEncoding": encoding
                    } } } }
                } } }
            })
        };
        let stamp = json!({ "type": "string", "format": "date-time" });
        // Array-modelled form data decodes each part to a one-member object of the array, which no codec converts.
        let (_files, diagnostics, has_errors) = compile_document(
            response(
                "multipart/form-data",
                json!({ "type": "array", "prefixItems": [
                    { "type": "object", "properties": { "at": stamp } }
                ] }),
                json!([{ "contentType": "text/plain" }]),
            ),
            date_mode,
        );
        assert!(has_errors, "{diagnostics:#?}");
        assert_eq!(
            refused(&diagnostics),
            [
                "response '200' entry 'multipart/form-data' applies a date/time transform, but its payload is the array its parts decode to rather than the shape its schema renders, and no emitted codec converts that array; set the representation back to string"
            ],
            "{diagnostics:#?}"
        );
        // A nested multipart part decodes to the tuple of its own parts, so a converting nested part is refused through its outer slot.
        let (_files, diagnostics, has_errors) = compile_document(
            response(
                "multipart/mixed",
                json!({ "type": "array", "prefixItems": [
                    { "type": "array", "prefixItems": [stamp] }
                ], "items": false }),
                json!([{ "contentType": "multipart/mixed", "prefixEncoding": [{ "contentType": "text/plain" }] }]),
            ),
            date_mode,
        );
        assert!(has_errors, "{diagnostics:#?}");
        assert_eq!(
            refused(&diagnostics),
            [
                "response '200' entry 'multipart/mixed' applies a date/time transform, but its payload is the array its parts decode to rather than the shape its schema renders, and no emitted codec converts that array; set the representation back to string"
            ],
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn a_checked_multipart_part_stream_converts_each_part_through_its_own_codec() {
        // OAS 3.2 §4.14.3.1.1: the item schema applies to each part, so a part checked as JSON or text is converted on its own, as each item of a JSON sequence is, before a declared header wraps it.
        let streamed = |media: &str, item: Value, encoding: Value| {
            json!({
                "openapi": "3.2.0",
                "info": { "title": "t", "version": "1" },
                "paths": { "/parts": { "get": {
                    "operationId": "readParts",
                    "responses": { "200": { "description": "ok", "content": { media: {
                        "itemSchema": item,
                        "itemEncoding": encoding
                    } } } }
                } } }
            })
        };
        let at = json!({ "type": "string", "format": "date-time" });
        for (document, data) in [
            (
                streamed(
                    "multipart/mixed",
                    at.clone(),
                    json!({ "contentType": "text/plain" }),
                ),
                "AsyncIterable<Date>",
            ),
            // A part listing JSON and text decodes each under its own media (§4.15.4.1), so a JSON part is parsed before its codec reads it.
            (
                streamed(
                    "multipart/mixed",
                    at.clone(),
                    json!({ "contentType": "application/json, text/plain" }),
                ),
                "AsyncIterable<Date>",
            ),
            (
                streamed(
                    "multipart/form-data",
                    json!({ "type": "object", "properties": { "at": at }, "required": ["at"] }),
                    json!({}),
                ),
                "AsyncIterable<{ at: Date }>",
            ),
            (
                streamed(
                    "multipart/mixed",
                    at.clone(),
                    json!({ "contentType": "application/json", "headers": { "X-Id": { "required": true, "schema": { "type": "string" } } } }),
                ),
                "AsyncIterable<{ body: Date; headers: { \"X-Id\": string } }>",
            ),
        ] {
            let (files, diagnostics, has_errors) = compile_document(document, date_mode);
            assert!(!has_errors, "{data}: {diagnostics:#?}");
            assert!(refused(&diagnostics).is_empty(), "{data}: {diagnostics:#?}");
            let codecs = &files
                .iter()
                .find(|file| file.relative_path == "client/transform/operations/readparts.ts")
                .expect("operation codecs")
                .content;
            assert!(
                codecs.contains("export function decodeReadPartsResponse200Part(value: ReadPartsResponse200PartWire, path: ApplicationPath = []): ReadPartsResponse200Part {"),
                "{codecs}"
            );
            let client = &files
                .iter()
                .find(|file| file.relative_path == "client/operations/readparts.ts")
                .expect("operation client")
                .content;
            assert!(
                client.contains("onItem: checkReadPartsResponse200Part }"),
                "{client}"
            );
            assert!(
                client.contains("function checkReadPartsResponse200Part(data: ReadPartsResponse200PartWire): unknown {\n  return decodeReadPartsResponse200Part(data);\n}"),
                "{client}"
            );
            assert!(
                client.contains(&format!(
                    "ok: true; status: 200; data: {data}; meta: ResponseMeta }}"
                )),
                "{client}"
            );
        }
    }

    #[test]
    fn an_unchecked_or_inexact_int64_multipart_part_stream_is_refused() {
        // A part that may arrive as byte media binds no per-part hook, so its conversion is refused, and so is an int64 a checked part reads as a string.
        let streamed = |item: Value, content_type: &str| {
            json!({
                "openapi": "3.2.0",
                "info": { "title": "t", "version": "1" },
                "paths": { "/parts": { "get": {
                    "operationId": "readParts",
                    "responses": { "200": { "description": "ok", "content": { "multipart/mixed": {
                        "itemSchema": item,
                        "itemEncoding": { "contentType": content_type }
                    } } } }
                } } }
            })
        };
        // A string part listing a byte media decodes it as text, which is not how that media writes it.
        let (_files, diagnostics, has_errors) = compile_document(
            streamed(
                json!({ "type": "string", "format": "date-time" }),
                "text/plain, image/png",
            ),
            date_mode,
        );
        assert!(has_errors, "{diagnostics:#?}");
        assert_eq!(
            refused(&diagnostics),
            [
                "response '200' entry 'multipart/mixed' applies a date/time transform, but its payload is the stream of items its parts decode to rather than the shape its schema renders, and no emitted codec converts that stream of items; set the representation back to string"
            ],
            "{diagnostics:#?}"
        );
        // A part listing JSON and text decodes each under its own media (§4.15.4.1), so it is checked and converted as a single media is, and a JSON part is parsed again with the lossless reviver; an int64 is lost only by a text part whose schema also admits a free string, which reads its digits as that string.
        let (_files, diagnostics, has_errors) = compile_document(
            streamed(
                json!({ "anyOf": [{ "type": "integer", "format": "int64" }, { "type": "string" }] }),
                "text/plain",
            ),
            bigint_mode,
        );
        assert!(has_errors, "{diagnostics:#?}");
        assert_eq!(
            refused(&diagnostics),
            [
                "response '200' entry 'multipart/mixed': the multipart item schema applies an int64 transform, but the part stream decoder reads a text part as its digits only where its schema admits an int64 as its one number and no string or only a closed set of strings, so it cannot preserve unsafe integer tokens in a text part; set the integer representation back to number"
            ],
            "{diagnostics:#?}"
        );
        // A part admitting an object beside its int64 reads its text media as the int64 its digits spell, so it loses none.
        let (files, diagnostics, has_errors) = compile_document(
            streamed(
                json!({ "anyOf": [{ "type": "integer", "format": "int64" }, { "type": "object" }] }),
                "application/json, text/plain",
            ),
            bigint_mode,
        );
        assert!(!has_errors, "{diagnostics:#?}");
        assert!(refused(&diagnostics).is_empty(), "{diagnostics:#?}");
        assert!(
            client_operation(&files, "readparts").contains(
                r#"slot: { naming: { kind: "unnamed" }, payload: "selected", admitted: ["application/json", "text/plain"], payloads: ["json", "text"], scalar: "int64" }"#
            ),
            "{}",
            client_operation(&files, "readparts")
        );
        // An unchecked part keeps the refusal of a payload no codec converts, whichever conversion its item schema applies, unless it decodes its int64 from its text.
        let (_files, diagnostics, has_errors) = compile_document(
            streamed(
                json!({ "type": "integer", "format": "int64" }),
                "application/xml, application/json",
            ),
            bigint_mode,
        );
        assert!(has_errors, "{diagnostics:#?}");
        assert_eq!(
            refused(&diagnostics),
            [
                "response '200' entry 'multipart/mixed' applies an int64 transform, but its payload is the stream of items its parts decode to rather than the shape its schema renders, and no emitted codec converts that stream of items; set the integer representation back to number"
            ],
            "{diagnostics:#?}"
        );
        // So does a checked part not decoded as each of its media types writes it: an object part listed as JSON and text decodes as JSON under both, so its text media is not read as written.
        let (_files, diagnostics, has_errors) = compile_document(
            streamed(
                json!({ "type": "object", "properties": { "at": { "type": "string", "format": "date-time" } } }),
                "application/json, text/plain",
            ),
            date_mode,
        );
        assert!(has_errors, "{diagnostics:#?}");
        assert_eq!(
            refused(&diagnostics),
            [
                "response '200' entry 'multipart/mixed' applies a date/time transform, but its payload is the stream of items its parts decode to rather than the shape its schema renders, and no emitted codec converts that stream of items; set the representation back to string"
            ],
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn a_nested_part_stream_slot_is_refused_for_its_int64_through_its_outer_slot() {
        // A streamed nested part decodes to the tuple of its own parts, which no hook converts, so its int64 is refused through the stream slot whatever its text part reads.
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "paths": { "/parts": { "get": {
                "operationId": "readParts",
                "responses": { "200": { "description": "ok", "content": { "multipart/mixed": {
                    "itemSchema": { "type": "array", "prefixItems": [{ "type": "integer", "format": "int64" }], "items": false },
                    "itemEncoding": { "contentType": "multipart/mixed", "prefixEncoding": [{ "contentType": "text/plain" }] }
                } } } }
            } } }
        });
        let (_files, diagnostics, has_errors) = compile_document(document.clone(), bigint_mode);
        assert!(has_errors, "{diagnostics:#?}");
        assert_eq!(
            refused(&diagnostics),
            [
                "response '200' entry 'multipart/mixed' applies an int64 transform, but its payload is the stream of items its parts decode to rather than the shape its schema renders, and no emitted codec converts that stream of items; set the integer representation back to number"
            ],
            "{diagnostics:#?}"
        );
        let (_files, diagnostics, has_errors) =
            compile_document(document, |_: &mut ResolvedConfig| {});
        assert!(!has_errors, "{diagnostics:#?}");
        assert!(refused(&diagnostics).is_empty(), "{diagnostics:#?}");
    }

    #[test]
    fn an_int64_multipart_part_stream_revives_a_json_part_and_reads_a_text_part_as_digits() {
        let streamed = |media: &str, item: Value, encoding: Value| {
            json!({
                "openapi": "3.2.0",
                "info": { "title": "t", "version": "1" },
                "paths": { "/parts": { "get": {
                    "operationId": "readParts",
                    "responses": { "200": { "description": "ok", "content": { media: {
                        "itemSchema": item,
                        "itemEncoding": encoding
                    } } } }
                } } }
            })
        };
        let counter = json!({ "type": "object", "properties": { "n": { "type": "integer", "format": "int64" } } });
        let int64 = json!({ "type": "integer", "format": "int64" });
        for (media, item, encoding, slot, lossless) in [
            (
                "multipart/mixed",
                counter.clone(),
                json!({ "contentType": "application/json" }),
                r#"{ naming: { kind: "unnamed" }, payload: "json" }"#,
                ", lossless: $losslessInt64Reviver",
            ),
            (
                "multipart/form-data",
                json!({ "type": "object", "properties": { "doc": counter }, "required": ["doc"], "maxProperties": 1 }),
                json!({ "contentType": "application/json" }),
                r#"{ naming: { kind: "named", name: "doc" }, payload: "json" }"#,
                ", lossless: $losslessInt64Reviver",
            ),
            (
                "multipart/mixed",
                int64.clone(),
                json!({ "contentType": "application/json, text/plain" }),
                r#"{ naming: { kind: "unnamed" }, payload: "selected", admitted: ["application/json", "text/plain"], payloads: ["json", "text"], scalar: "int64" }"#,
                ", lossless: $losslessInt64Reviver",
            ),
            (
                "multipart/mixed",
                int64,
                json!({ "contentType": "text/plain" }),
                r#"{ naming: { kind: "unnamed" }, payload: "text", scalar: "int64" }"#,
                // A text part is never JSON-parsed, so its entry carries no reviver.
                "",
            ),
        ] {
            let (files, diagnostics, has_errors) =
                compile_document(streamed(media, item, encoding), bigint_mode);
            assert!(!has_errors, "{slot}: {diagnostics:#?}");
            assert!(refused(&diagnostics).is_empty(), "{slot}: {diagnostics:#?}");
            let client = client_operation(&files, "readparts");
            assert!(
                client.contains(&format!(
                    "{{ multipartStream: decodeMultipartStream, plan: {{ slot: {slot}, limit: 67108864 }}, onItem: checkReadPartsResponse200Part{lossless} }}"
                )),
                "{slot}: {client}"
            );
            assert!(
                operation_module(&files, "readparts")
                    .is_some_and(|codecs| codecs
                        .contains("export function reviveReadPartsResponse200Part(",)),
                "{slot}"
            );
        }
    }

    #[test]
    fn a_converting_item_schema_of_a_streamed_multipart_request_is_refused() {
        // OAS 3.2 §4.14.3.1.1: each item is one part, framed after dispatch as the caller supplies it, so no codec converts it on the way out.
        let streamed = |item: Value, content_type: &str| {
            json!({
                "openapi": "3.2.0",
                "info": { "title": "t", "version": "1" },
                "paths": { "/parts": { "post": {
                    "operationId": "sendParts",
                    "requestBody": { "required": true, "content": { "multipart/mixed": {
                        "itemSchema": item,
                        "itemEncoding": { "contentType": content_type }
                    } } },
                    "responses": { "204": { "description": "ok" } }
                } } }
            })
        };
        let refusal = "request body 'multipart/mixed': the item schema applies a date/time conversion, but each part is framed as the caller supplies it, so its encoder does not carry the conversion through; set the representation back to string";
        for (item, content_type) in [
            (
                json!({ "type": "string", "format": "date-time" }),
                "text/plain",
            ),
            (
                json!({ "type": "object", "properties": {
                    "at": { "type": "string", "format": "date-time" },
                    "n": { "type": "integer", "format": "int64" }
                } }),
                "application/json",
            ),
        ] {
            let (_files, diagnostics, has_errors) =
                compile_document(streamed(item, content_type), date_and_bigint_mode);
            assert!(has_errors, "{diagnostics:#?}");
            assert_eq!(refused(&diagnostics), [refusal], "{diagnostics:#?}");
        }
        // An item no representation converts is sent as it is, and an int64 item alone is converted by its part codec.
        for (item, content_type) in [
            (json!({ "type": "string" }), "text/plain"),
            (
                json!({ "type": "integer", "format": "int64" }),
                "application/json",
            ),
        ] {
            let (_files, diagnostics, has_errors) =
                compile_document(streamed(item, content_type), date_and_bigint_mode);
            assert!(!has_errors, "{diagnostics:#?}");
            assert!(refused(&diagnostics).is_empty(), "{diagnostics:#?}");
        }
    }

    #[test]
    fn a_bigint_multipart_response_refusal_gives_integer_advice() {
        // An OpenAPI 3.2 part listing JSON and text reads its text as the string its schema also admits, so an int64 in that text is lost; before 3.2 a response reads no Encoding Object, so the part is text.
        let mut document = operation_document(
            json!({
                "operationId": "downloadCounter",
                "responses": {
                    "200": {
                        "description": "ok",
                        "content": {
                            "multipart/form-data": {
                                "schema": {
                                    "type": "object",
                                    "properties": {
                                        "counter": {
                                            "anyOf": [
                                                { "type": "integer", "format": "int64" },
                                                { "type": "string" }
                                            ]
                                        }
                                    }
                                },
                                "encoding": {
                                    "counter": { "contentType": "application/json, text/plain" }
                                }
                            }
                        }
                    }
                }
            }),
            json!({}),
        );
        document["openapi"] = json!("3.2.0");
        let (_files, diagnostics, has_errors) = compile_document(document, bigint_mode);

        assert!(has_errors, "{diagnostics:#?}");
        assert_eq!(
            refused(&diagnostics),
            [
                "response '200' entry 'multipart/form-data' applies an int64 transform, but its payload is the object its parts decode to rather than the shape its schema renders, and no emitted codec converts that object; set the integer representation back to number"
            ],
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn an_int64_text_part_decodes_its_digits_by_name_by_position_and_streamed() {
        let int64 = || json!({ "type": "integer", "format": "int64" });
        let response = |version: &str, media: &str, content: Value| {
            json!({
                "openapi": version,
                "info": { "title": "t", "version": "1" },
                "paths": { "/parts": { "get": {
                    "operationId": "readParts",
                    "responses": { "200": { "description": "ok", "content": { media: content } } }
                } } }
            })
        };
        let named = |version: &str, count: Value| {
            response(
                version,
                "multipart/form-data",
                json!({ "schema": { "type": "object", "properties": { "count": count } } }),
            )
        };
        let nullable = json!({ "type": "integer", "format": "int64", "nullable": true });
        // Each part decodes to the bigint its text spells, so the payload its parts decode to is the shape its schema renders and no codec converts it.
        for (label, document, plan) in [
            (
                "3.0 by name",
                named("3.0.3", nullable),
                r#"parts: [{ name: "count", payload: "text", scalar: "int64", repeated: false }]"#,
            ),
            (
                "3.1 by name",
                named("3.1.0", int64()),
                r#"parts: [{ name: "count", payload: "text", scalar: "int64", repeated: false }]"#,
            ),
            (
                "3.2 by position",
                response(
                    "3.2.0",
                    "multipart/mixed",
                    json!({ "schema": { "type": "array", "prefixItems": [int64()], "items": int64() } }),
                ),
                r#"prefix: [{ naming: { kind: "unnamed" }, payload: "text", scalar: "int64" }], rest: { naming: { kind: "unnamed" }, payload: "text", scalar: "int64" }"#,
            ),
            (
                "3.2 streamed",
                response("3.2.0", "multipart/mixed", json!({ "itemSchema": int64() })),
                r#"slot: { naming: { kind: "unnamed" }, payload: "text", scalar: "int64" }"#,
            ),
            (
                "3.1 by name under a union with null",
                named("3.1.0", json!({ "anyOf": [int64(), { "type": "null" }] })),
                r#"parts: [{ name: "count", payload: "text", scalar: "int64", repeated: false }]"#,
            ),
            (
                "3.2 by position under a union with null",
                response(
                    "3.2.0",
                    "multipart/mixed",
                    json!({ "schema": { "type": "array", "prefixItems": [{ "anyOf": [int64(), { "type": "null" }] }] } }),
                ),
                r#"prefix: [{ naming: { kind: "unnamed" }, payload: "text", scalar: "int64" }]"#,
            ),
            (
                "3.2 streamed under a type array with null",
                response(
                    "3.2.0",
                    "multipart/mixed",
                    json!({ "itemSchema": { "type": ["integer", "null"], "format": "int64" } }),
                ),
                r#"slot: { naming: { kind: "unnamed" }, payload: "text", scalar: "int64" }"#,
            ),
            (
                "3.2 streamed under a union with null",
                response(
                    "3.2.0",
                    "multipart/mixed",
                    json!({ "itemSchema": { "anyOf": [int64(), { "type": "null" }] } }),
                ),
                r#"slot: { naming: { kind: "unnamed" }, payload: "text", scalar: "int64" }"#,
            ),
            (
                "3.2 streamed under a closed string",
                response(
                    "3.2.0",
                    "multipart/mixed",
                    json!({ "itemSchema": { "anyOf": [int64(), { "type": "string", "enum": ["auto"] }] } }),
                ),
                r#"slot: { naming: { kind: "unnamed" }, payload: "text", scalar: "int64|string" }"#,
            ),
            (
                "3.2 streamed under a oneOf with a boolean",
                response(
                    "3.2.0",
                    "multipart/mixed",
                    json!({ "itemSchema": { "oneOf": [int64(), { "type": "boolean" }] } }),
                ),
                r#"slot: { naming: { kind: "unnamed" }, payload: "text", scalar: "int64|boolean" }"#,
            ),
            (
                "3.2 streamed under a $ref to a union",
                {
                    let mut document = response(
                        "3.2.0",
                        "multipart/mixed",
                        json!({ "itemSchema": { "$ref": "#/components/schemas/Reading" } }),
                    );
                    document["components"] = json!({ "schemas": { "Reading": { "anyOf": [int64(), { "type": "null" }] } } });
                    document
                },
                r#"slot: { naming: { kind: "unnamed" }, payload: "text", scalar: "int64" }"#,
            ),
            (
                "3.2 streamed under an allOf over a union",
                response(
                    "3.2.0",
                    "multipart/mixed",
                    json!({ "itemSchema": { "allOf": [{ "anyOf": [int64(), { "type": "null" }] }] } }),
                ),
                r#"slot: { naming: { kind: "unnamed" }, payload: "text", scalar: "int64" }"#,
            ),
            (
                "3.2 streamed by name",
                response(
                    "3.2.0",
                    "multipart/form-data",
                    json!({ "itemSchema": { "type": "object", "properties": { "count": int64() } } }),
                ),
                r#"slot: { naming: { kind: "named", name: "count" }, payload: "text", scalar: "int64" }"#,
            ),
            (
                "3.2 streamed under text or bytes",
                response(
                    "3.2.0",
                    "multipart/mixed",
                    json!({ "itemSchema": int64(), "itemEncoding": { "contentType": "text/plain, image/png" } }),
                ),
                r#"slot: { naming: { kind: "unnamed" }, payload: "text", scalar: "int64" }"#,
            ),
        ] {
            let (files, diagnostics, has_errors) = compile_document(document, bigint_mode);
            assert!(!has_errors, "{label}: {diagnostics:#?}");
            assert!(
                refused(&diagnostics).is_empty(),
                "{label}: {diagnostics:#?}"
            );
            let client = client_operation(&files, "readparts");
            assert!(client.contains(plan), "{label}: {client}");
        }
        // A part reading its int64 another way keeps the refusal: under an open string, beside a date/time, or nested under a part that reads it as an open string. A part admitting an object beside it now reads the text as the int64 its digits spell, and its JSON through its hook.
        let refusal = "response '200' entry 'multipart/form-data' applies an int64 transform, but its payload is the object its parts decode to rather than the shape its schema renders, and no emitted codec converts that object; set the integer representation back to number";
        let (_files, diagnostics, has_errors) = compile_document(
            named("3.1.0", json!({ "anyOf": [int64(), { "type": "string" }] })),
            bigint_mode,
        );
        assert!(has_errors, "{diagnostics:#?}");
        assert_eq!(refused(&diagnostics), [refusal], "{diagnostics:#?}");
        let (_files, diagnostics, has_errors) = compile_document(
            named("3.1.0", json!({ "anyOf": [int64(), { "type": "object" }] })),
            bigint_mode,
        );
        assert!(!has_errors, "{diagnostics:#?}");
        assert!(refused(&diagnostics).is_empty(), "{diagnostics:#?}");
        // An `allOf` of an int64 and another number renders as `Count & number`, which no bigint inhabits, so its part keeps the refusal.
        for (label, count) in [
            (
                "allOf over a $ref",
                json!({ "allOf": [{ "$ref": "#/components/schemas/Count" }, { "type": "integer", "minimum": 0 }] }),
            ),
            (
                "allOf over an int32",
                json!({ "allOf": [int64(), { "type": "integer", "format": "int32" }] }),
            ),
        ] {
            let mut document = named("3.1.0", count);
            document["components"] = json!({ "schemas": { "Count": int64() } });
            let (_files, diagnostics, has_errors) = compile_document(document, bigint_mode);
            assert!(has_errors, "{label}: {diagnostics:#?}");
            assert_eq!(
                refused(&diagnostics),
                [refusal],
                "{label}: {diagnostics:#?}"
            );
        }
        let (_files, diagnostics, has_errors) = compile_document(
            named(
                "3.1.0",
                json!({ "anyOf": [int64(), { "type": "string", "format": "date-time" }] }),
            ),
            date_and_bigint_mode,
        );
        assert!(has_errors, "{diagnostics:#?}");
        assert_eq!(
            refused(&diagnostics),
            [
                "response '200' entry 'multipart/form-data' applies a date/time transform, but its payload is the object its parts decode to rather than the shape its schema renders, and no emitted codec converts that object; set the representation back to string"
            ],
            "{diagnostics:#?}"
        );
        // A nested part is judged by the parts of its own body, so a nested text part reading its digits loses no int64.
        let (files, diagnostics, has_errors) = compile_document(
            response(
                "3.2.0",
                "multipart/mixed",
                json!({
                    "schema": { "type": "array", "prefixItems": [{ "type": "array", "prefixItems": [int64()] }] },
                    "prefixEncoding": [{ "contentType": "multipart/mixed", "prefixEncoding": [{ "contentType": "text/plain" }] }]
                }),
            ),
            bigint_mode,
        );
        assert!(!has_errors, "{diagnostics:#?}");
        assert!(refused(&diagnostics).is_empty(), "{diagnostics:#?}");
        let client = client_operation(&files, "readparts");
        assert!(
            client.contains(r#"nested: { prefix: [{ naming: { kind: "unnamed" }, payload: "text", scalar: "int64" }], rest: { naming: { kind: "unnamed" }, payload: "wire" }, required: 1 }"#),
            "{client}"
        );
        // A nested part whose own text part reads its digits as an open string keeps the refusal.
        let (_files, diagnostics, has_errors) = compile_document(
            response(
                "3.2.0",
                "multipart/mixed",
                json!({
                    "schema": { "type": "array", "prefixItems": [{ "type": "array", "prefixItems": [{ "anyOf": [int64(), { "type": "string" }] }] }] },
                    "prefixEncoding": [{ "contentType": "multipart/mixed", "prefixEncoding": [{ "contentType": "text/plain" }] }]
                }),
            ),
            bigint_mode,
        );
        assert!(has_errors, "{diagnostics:#?}");
        assert_eq!(
            refused(&diagnostics),
            [
                "response '200' entry 'multipart/mixed' applies an int64 transform, but its payload is the array its parts decode to rather than the shape its schema renders, and no emitted codec converts that array; set the integer representation back to number"
            ],
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn a_multipart_binary_part_does_not_claim_a_transform() {
        let (_files, diagnostics, has_errors) = compile_document(
            json!({
                "openapi": "3.0.3",
                "info": { "title": "t", "version": "1" },
                "paths": {
                    "/events": {
                        "post": {
                            "operationId": "downloadArchive",
                            "responses": {
                                "200": {
                                    "description": "ok",
                                    "content": {
                                        "multipart/form-data": {
                                            "schema": {
                                                "type": "object",
                                                "additionalProperties": false,
                                                "properties": {
                                                    "archive": {
                                                        "type": "string",
                                                        "format": "binary"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                },
                "components": { "schemas": event_schema() }
            }),
            date_mode,
        );

        assert!(!has_errors, "{diagnostics:#?}");
        assert!(refused(&diagnostics).is_empty(), "{diagnostics:#?}");
    }

    #[test]
    fn a_converting_open_multipart_fallback_is_refused() {
        let (_files, diagnostics, has_errors) = compile_document(
            operation_document(
                json!({
                    "operationId": "downloadEventFields",
                    "responses": {
                        "200": {
                            "description": "ok",
                            "content": {
                                "multipart/form-data": {
                                    "schema": {
                                        "type": "object",
                                        "additionalProperties": {
                                            "type": "string",
                                            "format": "date-time"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }),
                json!({}),
            ),
            date_mode,
        );

        assert!(has_errors, "{diagnostics:#?}");
        assert_eq!(
            refused(&diagnostics),
            [
                "response '200' entry 'multipart/form-data' applies a date/time transform, but its payload is the object its parts decode to rather than the shape its schema renders, and no emitted codec converts that object; set the representation back to string"
            ],
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn operations_without_allocated_names_or_files_emit_no_transform_module() {
        let response = json!({
            "200": {
                "description": "ok",
                "content": {
                    "application/json": {
                        "schema": { "type": "string", "format": "date-time" }
                    }
                }
            }
        });
        let (files, diagnostics, has_errors) = compile_document(
            json!({
                "openapi": "3.1.0",
                "info": { "title": "t", "version": "1" },
                "paths": {
                    "/invalid-name": {
                        "get": {
                            "operationId": "---",
                            "responses": response
                        }
                    },
                    "/invalid-file": {
                        "get": {
                            "operationId": "CON",
                            "responses": response
                        }
                    }
                }
            }),
            date_mode,
        );
        assert!(has_errors, "{diagnostics:#?}");
        for code in ["OASTS3001", "OASTS4001"] {
            assert!(
                diagnostics.iter().any(|diagnostic| diagnostic.code == code),
                "missing {code}: {diagnostics:#?}"
            );
        }
        assert!(files.iter().all(|file| {
            !file
                .relative_path
                .starts_with("client/transform/operations/")
        }));
    }

    #[test]
    fn an_inline_request_body_emits_an_operation_encoder() {
        let (files, diagnostics, has_errors) = compile_document(
            operation_document(
                json!({
                    "operationId": "recordInlineEvent",
                    "requestBody": {
                        "required": true,
                        "content": {
                            "application/json": {
                                "schema": {
                                    "type": "object",
                                    "required": ["startedAt"],
                                    "properties": {
                                        "startedAt": {
                                            "type": "string",
                                            "format": "date-time"
                                        }
                                    }
                                }
                            }
                        }
                    },
                    "responses": { "204": { "description": "done" } }
                }),
                json!({}),
            ),
            date_mode,
        );
        assert!(!has_errors, "{diagnostics:#?}");
        let content = operation_module(&files, "recordinlineevent").expect("operation codec");
        assert!(content.contains("import type { RecordInlineEventInput, RecordInlineEventInputWire } from \"../../operations/recordinlineevent.js\";"), "{content}");
        assert!(content.contains("export function encodeRecordInlineEventInput(value: RecordInlineEventInput, path: ApplicationPath = []): RecordInlineEventInputWire"), "{content}");
        assert!(
            content.contains("startedAt: encodeDateTimeDate(value.body.startedAt"),
            "{content}"
        );
    }

    #[test]
    fn an_inline_response_body_emits_an_operation_decoder() {
        let (files, diagnostics, has_errors) = compile_document(
            operation_document(
                json!({
                    "operationId": "readInlineEvent",
                    "responses": {
                        "200": {
                            "description": "ok",
                            "content": {
                                "application/json": {
                                    "schema": {
                                        "type": "object",
                                        "required": ["acceptedAt"],
                                        "properties": {
                                            "acceptedAt": {
                                                "type": "string",
                                                "format": "date-time"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }),
                json!({}),
            ),
            date_mode,
        );
        assert!(!has_errors, "{diagnostics:#?}");
        let content = operation_module(&files, "readinlineevent").expect("operation codec");
        assert!(content.contains("export function decodeReadInlineEventResponse200(value: ReadInlineEventResponse200Wire, path: ApplicationPath = []): ReadInlineEventResponse200"), "{content}");
        assert!(
            content.contains("acceptedAt: decodeDateTimeDate(value.acceptedAt"),
            "{content}"
        );
    }

    #[test]
    fn an_int64_response_reviver_guards_transform_failures() {
        let (files, diagnostics, has_errors) = compile_document(
            operation_document(
                json!({
                    "operationId": "readCounter",
                    "responses": {
                        "200": {
                            "description": "ok",
                            "content": {
                                "application/json": {
                                    "schema": {
                                        "type": "object",
                                        "required": ["id"],
                                        "properties": {
                                            "id": { "type": "integer", "format": "int64" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }),
                json!({}),
            ),
            bigint_mode,
        );
        assert!(!has_errors, "{diagnostics:#?}");
        let content = operation_module(&files, "readcounter").expect("operation codec");
        assert!(
            content.contains("return guarded(() => (withLosslessJson(lossless"),
            "{content}"
        );
        assert!(content.contains("\"response\""), "{content}");
    }

    #[test]
    fn response_media_shapes_cover_text_binary_and_media_unions() {
        let timed = json!({
            "type": "object",
            "required": ["acceptedAt"],
            "properties": {
                "acceptedAt": { "type": "string", "format": "date-time" }
            }
        });
        let (files, diagnostics, has_errors) = compile_document(
            operation_document(
                json!({
                    "operationId": "readMediaEvent",
                    "responses": {
                        "200": {
                            "description": "json or text",
                            "content": {
                                "application/json": { "schema": timed },
                                "text/plain": { "schema": { "type": "string" } }
                            }
                        },
                        "201": {
                            "description": "json or binary",
                            "content": {
                                "application/json": { "schema": timed },
                                "application/octet-stream": {
                                    "schema": { "type": "string", "format": "binary" }
                                }
                            }
                        }
                    }
                }),
                json!({}),
            ),
            date_mode,
        );
        assert!(!has_errors, "{diagnostics:#?}");
        let content = operation_module(&files, "readmediaevent").expect("operation codec");
        // Only the JSON entry of each branch converts; the text and binary entries render `string`
        // and `unknown`, which are the same declaration on both surfaces.
        assert!(
            content.contains(
                "acceptedAt: decodeDateTimeDate(value.acceptedAt, P0, pushPath(path, \"acceptedAt\"))"
            ),
            "{content}"
        );
        for name in [
            "ReadMediaEventResponse200ApplicationJson",
            "ReadMediaEventResponse201ApplicationJson",
        ] {
            assert!(
                content.contains(&format!(
                    "export function decode{name}(value: {name}Wire, path: ApplicationPath = []): {name}"
                )),
                "{content}"
            );
        }
        assert!(
            !content.contains("decodeReadMediaEventResponse200("),
            "the status-wide codec has no caller once the branch narrows: {content}"
        );
        // The entry is tagged even though it is the branch's only JSON one, because these names
        // index the arm space — one arm per declared entry — while the validators artifact tags the
        // JSON subset and leaves a lone JSON entry untagged.
        let client = client_operation(&files, "readmediaevent");
        assert!(
            client.contains("export type ReadMediaEventResponse200ApplicationJsonWire = "),
            "{client}"
        );
    }

    #[test]
    fn a_referenced_request_body_delegates_to_the_component_pair() {
        let (files, diagnostics, has_errors) = compile_document(
            operation_document(
                json!({
                    "operationId": "recordEvent",
                    "requestBody": {
                        "required": true,
                        "content": {
                            "application/json": {
                                "schema": { "$ref": "#/components/schemas/EventDraft" }
                            }
                        }
                    },
                    "responses": { "204": { "description": "done" } }
                }),
                json!({
                    "EventDraft": {
                        "type": "object",
                        "required": ["occurredAt"],
                        "properties": {
                            "occurredAt": { "type": "string", "format": "date-time" }
                        }
                    }
                }),
            ),
            date_mode,
        );
        assert!(!has_errors, "{diagnostics:#?}");
        let content = operation_module(&files, "recordevent").expect("operation codec");
        assert!(
            content.contains("import { encodeEventDraft } from \"../components/eventdraft.js\";"),
            "{content}"
        );
        assert!(content.contains("export function encodeRecordEventInput(value: RecordEventInput, path: ApplicationPath = []): RecordEventInputWire"), "{content}");
        assert!(
            content.contains("body: encodeEventDraft(value.body, pushPath(path, \"body\"))"),
            "{content}"
        );
        assert!(!content.contains("encodeDateTimeDate"), "{content}");
    }

    #[test]
    fn transforming_parameters_emit_a_wire_request_and_convert_arrays_element_wise() {
        let (files, diagnostics, has_errors) = compile_document(
            json!({
                "openapi": "3.1.0",
                "info": { "title": "t", "version": "1" },
                "paths": {
                    "/events/{occurredAt}": {
                        "get": {
                            "operationId": "readEvent",
                            "parameters": [
                                {
                                    "name": "occurredAt",
                                    "in": "path",
                                    "required": true,
                                    "schema": { "type": "string", "format": "date-time" }
                                },
                                {
                                    "name": "window",
                                    "in": "query",
                                    "schema": {
                                        "type": "array",
                                        "items": { "type": "string", "format": "date-time" }
                                    }
                                }
                            ],
                            "responses": { "204": { "description": "done" } }
                        }
                    }
                }
            }),
            date_mode,
        );
        assert!(!has_errors, "{diagnostics:#?}");
        let types = operation_types(&files, "readevent");
        assert!(
            types.contains("export type ReadEventRequestWire ="),
            "{types}"
        );
        assert!(types.contains("occurredAt: string;"), "{types}");
        assert!(types.contains("window?: string[];"), "{types}");

        let content = operation_module(&files, "readevent").expect("operation codec");
        assert!(
            content.contains("encodeDateTimeDate(value.path.occurredAt"),
            "{content}"
        );
        assert!(
            content.contains("value.query.window.map((item0, index0) => encodeDateTimeDate(item0"),
            "{content}"
        );
        assert!(content.contains("export function encodeReadEventInput(value: ReadEventInput, path: ApplicationPath = []): ReadEventInputWire"), "{content}");
    }

    #[test]
    fn integer_bigint_flat_parameters_stay_bigint_while_content_json_encodes() {
        let (files, diagnostics, has_errors) = compile_document(
            json!({
                "openapi": "3.1.0",
                "info": { "title": "t", "version": "1" },
                "paths": {
                    "/counters/{id}": {
                        "get": {
                            "operationId": "readCounter",
                            "parameters": [
                                {
                                    "name": "id",
                                    "in": "path",
                                    "required": true,
                                    "schema": { "type": "integer", "format": "int64" }
                                },
                                {
                                    "name": "filter",
                                    "in": "query",
                                    "required": true,
                                    "content": {
                                        "application/json": {
                                            "schema": { "type": "integer", "format": "int64" }
                                        }
                                    }
                                }
                            ],
                            "responses": { "204": { "description": "done" } }
                        }
                    }
                }
            }),
            bigint_mode,
        );
        assert!(!has_errors, "{diagnostics:#?}");
        let client = files
            .iter()
            .find(|file| file.relative_path == "client/operations/readcounter.ts")
            .expect("client operation");
        assert!(client.content.contains("id: bigint;"), "{}", client.content);
        assert!(
            client.content.contains("filter: bigint;"),
            "{}",
            client.content
        );
        let content = operation_module(&files, "readcounter").expect("operation codec");
        assert!(
            content.contains("encodeInt64(value.query.filter"),
            "{content}"
        );
        assert!(!content.contains("encodeInt64(value.path.id"), "{content}");
    }

    #[test]
    fn a_part_header_takes_its_application_type_unless_a_date_transform_reaches_it() {
        // No codec runs on a part header and the encoder writes it with `String()`: a bigint's digits go out exactly, while a `Date` would be refused, so a date/time header keeps its wire `string`.
        let headers = json!({
            "X-Idx": { "required": true, "schema": { "type": "integer", "format": "int64" } },
            "X-At": { "schema": { "type": "string", "format": "date-time" } },
            "X-Ref": { "schema": { "$ref": "#/components/schemas/Id" } }
        });
        let (files, diagnostics, has_errors) = compile_document(
            json!({
                "openapi": "3.2.0",
                "info": { "title": "t", "version": "1" },
                "paths": {
                    "/pos": { "post": {
                        "operationId": "postPos",
                        "requestBody": { "required": true, "content": { "multipart/mixed": {
                            "schema": { "type": "array", "prefixItems": [{ "type": "string" }], "items": false },
                            "prefixEncoding": [{ "contentType": "text/plain", "headers": headers }]
                        } } },
                        "responses": { "204": { "description": "done" } }
                    } },
                    "/stream": { "post": {
                        "operationId": "postStream",
                        "requestBody": { "required": true, "content": { "multipart/mixed": {
                            "itemSchema": { "type": "string" },
                            "itemEncoding": { "contentType": "text/plain", "headers": headers }
                        } } },
                        "responses": { "204": { "description": "done" } }
                    } }
                },
                "components": { "schemas": { "Id": { "type": "integer", "format": "int64" } } }
            }),
            date_and_bigint_mode,
        );
        assert!(!has_errors, "{diagnostics:#?}");
        let client = |stem: &str| {
            &files
                .iter()
                .find(|file| file.relative_path == format!("client/operations/{stem}.ts"))
                .expect("client operation")
                .content
        };
        let part =
            "{ body: string; headers: { \"X-Idx\": bigint; \"X-At\"?: string; \"X-Ref\"?: Id } }";
        let positional = client("postpos");
        assert!(
            positional.contains(&format!("  body: [{part}];\n")),
            "{positional}"
        );
        assert!(
            positional.contains("import type { Id } from \"../../types/components/id.js\";\n"),
            "{positional}"
        );
        let streamed = client("poststream");
        assert!(
            streamed.contains(&format!(
                "  body: AsyncIterable<{part}> | Iterable<{part}>;\n"
            )),
            "{streamed}"
        );
        assert!(!streamed.contains("rawJSON"), "{streamed}");
    }

    #[test]
    fn non_json_parameters_and_form_fields_encode_dates_without_encoding_int64() {
        let (files, diagnostics, has_errors) = compile_document(
            operation_document(
                json!({
                    "operationId": "submitMixedCounter",
                    "parameters": [{
                        "name": "filter",
                        "in": "query",
                        "required": true,
                        "style": "deepObject",
                        "explode": true,
                        "schema": { "$ref": "#/components/schemas/DatedCounter" }
                    }],
                    "requestBody": {
                        "required": true,
                        "content": {
                            "application/x-www-form-urlencoded": {
                                "schema": {
                                    "type": "object",
                                    "required": ["values"],
                                    "properties": {
                                        "values": {
                                            "type": "array",
                                            "items": {
                                                "oneOf": [
                                                    { "type": "string", "format": "date-time" },
                                                    { "type": "integer", "format": "int64" }
                                                ]
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    },
                    "responses": { "204": { "description": "done" } }
                }),
                json!({
                    "DatedCounter": {
                        "type": "object",
                        "required": ["at", "id"],
                        "properties": {
                            "at": { "type": "string", "format": "date-time" },
                            "id": { "type": "integer", "format": "int64" }
                        }
                    }
                }),
            ),
            date_and_bigint_mode,
        );
        assert!(!has_errors, "{diagnostics:#?}");
        let content = operation_module(&files, "submitmixedcounter").expect("operation codec");
        assert!(
            content.contains("encodeDatedCounterNonJson(value.query.filter"),
            "{content}"
        );
        assert!(content.contains("encodeDateTimeDate(item0"), "{content}");
        assert!(!content.contains("encodeInt64"), "{content}");
        let component = files
            .iter()
            .find(|file| file.relative_path == "client/transform/components/datedcounter.ts")
            .map(|file| file.content.as_str())
            .expect("component codec");
        let non_json = component
            .split_once("export function encodeDatedCounterNonJson")
            .map(|(_, body)| body)
            .expect("non-JSON component encoder");
        assert!(
            non_json.contains("encodeDateTimeDate(value.at"),
            "{component}"
        );
        assert!(!non_json.contains("encodeInt64"), "{component}");
        let client = client_operation(&files, "submitmixedcounter");
        assert!(
            client.contains("import type { DatedCounter, DatedCounterWire }"),
            "{client}"
        );
    }

    #[test]
    fn a_caller_serialized_transform_emits_no_input_encoder() {
        let (files, diagnostics, has_errors) = compile_document(
            operation_document(
                json!({
                    "operationId": "readOpaqueEvent",
                    "parameters": [{
                        "name": "occurredAt",
                        "in": "query",
                        "content": {
                            "application/octet-stream": {
                                "schema": { "type": "string", "format": "date-time" }
                            }
                        }
                    }],
                    "responses": { "204": { "description": "done" } }
                }),
                json!({}),
            ),
            date_mode,
        );
        assert!(!has_errors, "{diagnostics:#?}");
        assert!(operation_module(&files, "readopaqueevent").is_none());
    }

    #[test]
    fn a_caller_serialized_only_group_is_omitted_from_a_body_encoder() {
        let (files, diagnostics, has_errors) = compile_document(
            operation_document(
                json!({
                    "operationId": "recordOpaqueEvent",
                    "parameters": [{
                        "name": "opaque",
                        "in": "query",
                        "content": {
                            "application/octet-stream": {
                                "schema": { "type": "string", "format": "date-time" }
                            }
                        }
                    }],
                    "requestBody": {
                        "required": true,
                        "content": {
                            "application/json": {
                                "schema": {
                                    "type": "object",
                                    "required": ["occurredAt"],
                                    "properties": {
                                        "occurredAt": {
                                            "type": "string",
                                            "format": "date-time"
                                        }
                                    }
                                }
                            }
                        }
                    },
                    "responses": { "204": { "description": "done" } }
                }),
                json!({}),
            ),
            date_mode,
        );
        assert!(!has_errors, "{diagnostics:#?}");
        let content = operation_module(&files, "recordopaqueevent").expect("operation codec");
        assert!(
            content.contains("occurredAt: encodeDateTimeDate(value.body.occurredAt"),
            "{content}"
        );
        assert!(!content.contains("value.query"), "{content}");
    }

    #[test]
    fn input_parameter_groups_follow_client_names_and_optionality() {
        let (files, diagnostics, has_errors) = compile_document(
            operation_document(
                json!({
                    "operationId": "filterEvents",
                    "parameters": [
                        {
                            "name": "opaque",
                            "in": "query",
                            "required": true,
                            "content": {
                                "application/octet-stream": {
                                    "schema": { "type": "string", "format": "date-time" }
                                }
                            }
                        },
                        {
                            "name": "since",
                            "in": "query",
                            "schema": { "type": "string", "format": "date-time" }
                        },
                        {
                            "name": "X-At",
                            "in": "header",
                            "schema": { "type": "string", "format": "date-time" }
                        },
                        {
                            "name": "session-at",
                            "in": "cookie",
                            "schema": { "type": "string", "format": "date-time" }
                        }
                    ],
                    "responses": { "204": { "description": "done" } }
                }),
                json!({}),
            ),
            date_mode,
        );
        assert!(!has_errors, "{diagnostics:#?}");
        let content = operation_module(&files, "filterevents").expect("operation codec");
        assert!(!content.contains("value.query === undefined"), "{content}");
        assert!(
            content.contains("value.header === undefined ? {} : { header:"),
            "{content}"
        );
        assert!(
            content.contains("value.cookie === undefined ? {} : { cookie:"),
            "{content}"
        );
        assert!(
            content.contains("\"X-At\": encodeDateTimeDate(value.header[\"X-At\"]"),
            "{content}"
        );
        assert!(
            content.contains("\"session-at\": encodeDateTimeDate(value.cookie[\"session-at\"]"),
            "{content}"
        );
        assert!(!content.contains("opaque"), "{content}");
    }

    #[test]
    fn an_operation_reaching_no_transform_emits_no_operation_module() {
        let (files, diagnostics, has_errors) = compile_document(
            operation_document(
                json!({
                    "operationId": "readLabel",
                    "parameters": [
                        {
                            "name": "label",
                            "in": "query",
                            "schema": { "type": "string" }
                        }
                    ],
                    "responses": {
                        "200": {
                            "description": "ok",
                            "content": {
                                "application/json": {
                                    "schema": {
                                        "type": "object",
                                        "properties": { "label": { "type": "string" } }
                                    }
                                }
                            }
                        }
                    }
                }),
                json!({}),
            ),
            date_mode,
        );
        assert!(!has_errors, "{diagnostics:#?}");
        assert!(operation_module(&files, "readlabel").is_none());
    }

    #[test]
    fn a_querystring_reaching_a_transform_converts_before_it_is_sent() {
        let window = json!({
            "type": "object",
            "properties": {
                "since": { "type": "string", "format": "date-time" },
                "count": { "type": "integer", "format": "int64" }
            }
        });
        let operation = |id: &str, media: Value| {
            json!({
                "get": {
                    "operationId": id,
                    "parameters": [
                        { "name": "window", "in": "querystring", "required": true, "content": media }
                    ],
                    "responses": { "204": { "description": "ok" } }
                }
            })
        };
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/form": operation(
                    "formWindow",
                    json!({ "application/x-www-form-urlencoded": { "schema": window } })
                ),
                "/json": operation("jsonWindow", json!({ "application/json": { "schema": window } })),
                "/text": operation(
                    "textSince",
                    json!({ "text/plain": { "schema": { "type": "string", "format": "date-time" } } })
                ),
                "/nullable-text": operation(
                    "nullableSince",
                    json!({ "text/plain": { "schema": { "type": ["string", "null"], "format": "date-time" } } })
                ),
                "/raw": operation("rawWindow", json!({ "application/jsonpath": { "schema": window } })),
                "/mixed": {
                    "get": {
                        "operationId": "mixedWindow",
                        "parameters": [
                            {
                                "name": "since",
                                "in": "header",
                                "schema": { "type": "string", "format": "date-time" }
                            },
                            {
                                "name": "label",
                                "in": "querystring",
                                "content": { "text/plain": { "schema": { "type": "string" } } }
                            }
                        ],
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });
        let (files, diagnostics, has_errors) = compile_document(document, date_and_bigint_mode);
        assert!(!has_errors, "{diagnostics:#?}");
        let encoder = |base: &str| {
            let content = operation_module(&files, base).expect("operation codec");
            let start = content
                .find("export function encode")
                .expect("input encoder");
            let end = start + content[start..].find("\n}\n").expect("encoder end");
            content[start..end + 3].to_owned()
        };
        assert_eq!(
            encoder("formwindow"),
            "export function encodeFormWindowInput(value: FormWindowInput, path: ApplicationPath = []): FormWindowInputWire {\n  return guarded(() => ({\n    ...value,\n    querystring: {\n      ...omit(value.querystring, \"since\"),\n      ...(value.querystring.since === undefined ? {} : { since: encodeDateTimeDate(value.querystring.since, P0, pushPath(pushPath(path, \"querystring\"), \"since\")) }),\n    },\n  }), \"request\", P1);\n}\n"
        );
        assert_eq!(
            encoder("jsonwindow"),
            "export function encodeJsonWindowInput(value: JsonWindowInput, path: ApplicationPath = []): JsonWindowInputWire {\n  return guarded(() => ({\n    ...value,\n    querystring: {\n      ...omit(omit(value.querystring, \"since\"), \"count\"),\n      ...(value.querystring.since === undefined ? {} : { since: encodeDateTimeDate(value.querystring.since, P0, pushPath(pushPath(path, \"querystring\"), \"since\")) }),\n      ...(value.querystring.count === undefined ? {} : { count: encodeInt64(value.querystring.count, P1, pushPath(pushPath(path, \"querystring\"), \"count\")) }),\n    },\n  }), \"request\", P2);\n}\n"
        );
        assert_eq!(
            encoder("textsince"),
            "export function encodeTextSinceInput(value: TextSinceInput, path: ApplicationPath = []): TextSinceInputWire {\n  return guarded(() => ({\n    ...value,\n    querystring: encodeDateTimeDate(value.querystring, P0, pushPath(path, \"querystring\")),\n  }), \"request\", P1);\n}\n"
        );
        let form = client_operation(&files, "formwindow");
        assert!(
            form.contains("export type FormWindowInputWire = {\n  querystring: {\n    since?: string;\n    count?: bigint;\n  };\n};"),
            "{form}"
        );
        assert!(
            form.contains("    wire = encodeFormWindowInput(input);\n"),
            "{form}"
        );
        let json = client_operation(&files, "jsonwindow");
        assert!(
            json.contains("export type JsonWindowInputWire = {\n  querystring: {\n    since?: string;\n    count?: number | bigint | { readonly rawJSON: string };\n  };\n};"),
            "{json}"
        );
        let text = client_operation(&files, "textsince");
        assert!(
            text.contains("export type TextSinceInput = {\n  querystring: Date;\n};\n"),
            "{text}"
        );
        assert!(
            text.contains("export type TextSinceInputWire = {\n  querystring: string;\n};\n"),
            "{text}"
        );
        // The caller passes no null, but the codec is the schema's, so the value it hands the encoder keeps the null branch.
        let nullable = client_operation(&files, "nullablesince");
        assert!(
            nullable.contains(
                "export type NullableSinceInput = {\n  querystring: NonNullable<Date | null>;\n};\n"
            ),
            "{nullable}"
        );
        assert!(
            nullable.contains(
                "export type NullableSinceInputWire = {\n  querystring: string | null;\n};\n"
            ),
            "{nullable}"
        );
        // A querystring that converts nothing keeps its one form beside a header that converts.
        let mixed = client_operation(&files, "mixedwindow");
        assert!(
            mixed.contains("export type MixedWindowInputWire = {\n  querystring?: string;\n  header?: {\n    since?: string;\n  };\n};"),
            "{mixed}"
        );
        // The caller's pre-serialized string has no application form to convert.
        assert_eq!(operation_module(&files, "rawwindow"), None);
        assert!(
            !client_operation(&files, "rawwindow").contains("InputWire"),
            "{}",
            client_operation(&files, "rawwindow")
        );
    }

    #[test]
    fn a_querystring_converts_its_int64_leaves_only_where_it_is_json() {
        let counter = json!({
            "type": "object",
            "properties": { "count": { "type": "integer", "format": "int64" } }
        });
        let operation = |id: &str, media: &str| {
            json!({
                "get": {
                    "operationId": id,
                    "parameters": [{
                        "name": "counter",
                        "in": "querystring",
                        "content": { media: { "schema": counter } }
                    }],
                    "responses": { "204": { "description": "ok" } }
                }
            })
        };
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/json": operation("jsonCounter", "application/json"),
                "/form": operation("formCounter", "application/x-www-form-urlencoded")
            }
        });
        let (files, diagnostics, has_errors) = compile_document(document, bigint_mode);
        assert!(!has_errors, "{diagnostics:#?}");
        let json = operation_module(&files, "jsoncounter").expect("JSON querystring codec");
        assert!(json.contains("encodeInt64"), "{json}");
        // A form field is sent through its text serializer, which takes the bigint itself.
        assert_eq!(operation_module(&files, "formcounter"), None);
    }
}

#[cfg(test)]
mod temporal_reference_tests {
    use super::TRANSFORM_RUNTIME_TS;

    /// The transform runtime carries the directive in its own source rather than getting it from
    /// the inserter, so it needs the separate strip — and this is what says so if the asset's first
    /// line ever moves.
    #[test]
    fn the_embedded_transform_runtime_leads_with_the_temporal_reference() {
        assert!(
            TRANSFORM_RUNTIME_TS
                .starts_with("/// <reference lib=\"esnext.temporal\" preserve=\"true\" />\n")
        );
        assert_eq!(
            crate::emit::strip_temporal_reference(TRANSFORM_RUNTIME_TS, false),
            TRANSFORM_RUNTIME_TS
        );
        let stripped = crate::emit::strip_temporal_reference(TRANSFORM_RUNTIME_TS, true);
        assert!(!stripped.starts_with("/// <reference"));
        assert!(
            stripped.contains("Temporal."),
            "the asset still names Temporal"
        );
    }
}

#[cfg(test)]
mod sequence_tests {
    use serde_json::{Value, json};

    use super::tests::compile_document;
    use crate::config::{DateTimeRepresentation, IntegerRepresentation, ResolvedConfig};

    fn feed_document(media: &str, item: Value) -> Value {
        json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "paths": { "/feed": { "get": {
                "operationId": "watchFeed",
                "responses": { "200": { "description": "streamed", "content": {
                    media: { "itemSchema": item }
                } } }
            } } }
        })
    }

    fn bigint_mode(config: &mut ResolvedConfig) {
        config.types.integer = IntegerRepresentation::Bigint;
    }

    #[test]
    fn a_json_sequence_converts_each_item_through_its_own_codec() {
        let (files, diagnostics, has_errors) = compile_document(
            feed_document(
                "application/jsonl",
                json!({ "type": "object", "properties": { "at": { "type": "string", "format": "date-time" } } }),
            ),
            |config| config.types.date_time = DateTimeRepresentation::Date,
        );
        assert!(!has_errors, "{diagnostics:#?}");
        let codecs = &files
            .iter()
            .find(|file| file.relative_path == "client/transform/operations/watchfeed.ts")
            .expect("operation codecs")
            .content;
        assert!(
            codecs.contains("export function decodeWatchFeedResponse200Item(value: WatchFeedResponse200ItemWire, path: ApplicationPath = []): WatchFeedResponse200Item {"),
            "{codecs}"
        );
        let client = &files
            .iter()
            .find(|file| file.relative_path == "client/operations/watchfeed.ts")
            .expect("operation client")
            .content;
        assert!(
            client.contains("{ sequence: decodeJsonSequence, framing: \"json-lines\", onItem: checkWatchFeedResponse200Item }"),
            "{client}"
        );
    }

    #[test]
    fn every_json_parsed_stream_revives_an_int64_item_and_a_text_data_event_parses_nothing() {
        let int64 = json!({ "type": "object", "properties": { "n": { "type": "integer", "format": "int64" } } });
        let sse_31 = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": { "/feed": { "get": {
                "operationId": "watchFeed",
                "responses": { "200": { "description": "streamed", "content": {
                    "text/event-stream": { "schema": int64 }
                } } }
            } } }
        });
        for (document, pair, entry) in [
            (
                feed_document("application/jsonl", int64.clone()),
                "WatchFeedResponse200Item",
                "{ sequence: decodeJsonSequence, framing: \"json-lines\", onItem: checkWatchFeedResponse200Item, lossless: $losslessInt64Reviver }",
            ),
            (
                feed_document("application/json-seq", int64.clone()),
                "WatchFeedResponse200Item",
                "{ sequence: decodeJsonSequence, framing: \"json-seq\", onItem: checkWatchFeedResponse200Item, lossless: $losslessInt64Reviver }",
            ),
            (
                feed_document(
                    "text/event-stream",
                    json!({ "type": "object", "properties": { "data": {
                        "type": "string",
                        "contentMediaType": "application/json",
                        "contentSchema": int64
                    } } }),
                ),
                "WatchFeedResponse200Event",
                "{ sse: decodeSseStream, onEvent: checkWatchFeedResponse200Event, lossless: $losslessInt64Reviver }",
            ),
            (
                sse_31,
                "WatchFeedResponse200Event",
                "{ sse: decodeSseStream, onEvent: checkWatchFeedResponse200Event, lossless: $losslessInt64Reviver }",
            ),
        ] {
            let (files, diagnostics, has_errors) = compile_document(document, bigint_mode);
            assert!(!has_errors, "{entry}: {diagnostics:#?}");
            assert!(diagnostics.is_empty(), "{entry}: {diagnostics:#?}");
            let client = &files
                .iter()
                .find(|file| file.relative_path == "client/operations/watchfeed.ts")
                .expect("operation client")
                .content;
            assert!(client.contains(entry), "{client}");
            assert!(
                client.contains(&format!(
                    "function check{pair}(data: {pair}Wire, lossless: unknown): unknown {{\n  const revived = revive{pair}(data, lossless);\n"
                )),
                "{client}"
            );
            let codecs = &files
                .iter()
                .find(|file| file.relative_path == "client/transform/operations/watchfeed.ts")
                .expect("operation codecs")
                .content;
            assert!(
                codecs.contains(&format!(
                    "export function revive{pair}(value: {pair}Wire, lossless: unknown, path: ApplicationPath = []): {pair}Wire {{"
                )),
                "{codecs}"
            );
        }
        // A text-data event parses nothing, so its integer reaches the codec as the declared value, and its check takes no lossless value.
        let (files, diagnostics, _has_errors) = compile_document(
            feed_document(
                "text/event-stream",
                json!({ "type": "object", "properties": { "data": { "type": "string" }, "retry": { "type": "integer", "format": "int64" } } }),
            ),
            bigint_mode,
        );
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let client = &files
            .iter()
            .find(|file| file.relative_path == "client/operations/watchfeed.ts")
            .expect("operation client")
            .content;
        assert!(
            client.contains(
                "{ sse: decodeSseStream, onEvent: checkWatchFeedResponse200Event, data: \"text\" }"
            ),
            "{client}"
        );
        assert!(
            client.contains("function checkWatchFeedResponse200Event(data: WatchFeedResponse200EventWire): unknown {\n  return decodeWatchFeedResponse200Event(data);\n}\n"),
            "{client}"
        );
        assert!(!client.contains("losslessInt64Reviver"), "{client}");
    }

    #[test]
    fn a_converting_part_of_a_body_encoded_by_position_is_refused() {
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "paths": { "/upload": { "post": {
                "operationId": "upload",
                "requestBody": { "required": true, "content": { "multipart/mixed": {
                    "schema": {
                        "type": "array",
                        "prefixItems": [{ "type": "string", "format": "date-time" }, { "type": "string" }],
                        "items": { "type": "string", "format": "date-time" }
                    }
                } } },
                "responses": { "204": { "description": "accepted" } }
            } } }
        });
        let (_files, diagnostics, has_errors) = compile_document(document, |config| {
            config.types.date_time = DateTimeRepresentation::Date;
        });
        assert!(has_errors);
        let refused = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == "OASTS4302")
            .map(|diagnostic| {
                (
                    diagnostic
                        .json_pointer
                        .as_deref()
                        .unwrap_or_default()
                        .to_owned(),
                    diagnostic.message.clone(),
                )
            })
            .collect::<Vec<_>>();
        // Diagnostics come sorted by pointer.
        let reason = "applies a date/time conversion its encoder does not carry through; set the representation back to string";
        assert_eq!(
            refused,
            vec![
                (
                    "/paths/~1upload/post/requestBody/content/multipart~1mixed/schema/items".to_owned(),
                    format!("request body 'multipart/mixed' is encoded by position, and every part past the prefix {reason}"),
                ),
                (
                    "/paths/~1upload/post/requestBody/content/multipart~1mixed/schema/prefixItems/0".to_owned(),
                    format!("request body 'multipart/mixed' is encoded by position, and part 0 {reason}"),
                ),
            ]
        );
    }

    #[test]
    fn a_converting_slot_of_array_modelled_form_data_or_a_nested_part_is_refused() {
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/form": { "post": {
                    "operationId": "form",
                    "requestBody": { "required": true, "content": { "multipart/form-data": {
                        "schema": {
                            "type": "array",
                            "prefixItems": [
                                { "type": "object", "properties": { "at": { "type": "string", "format": "date-time" } } },
                                { "type": "object", "properties": { "note": { "type": "string" } } }
                            ],
                            "items": { "type": "object", "properties": { "when": { "type": "string", "format": "date-time" } } }
                        }
                    } } },
                    "responses": { "204": { "description": "accepted" } }
                } },
                "/bundle": { "post": {
                    "operationId": "bundle",
                    "requestBody": { "required": true, "content": { "multipart/mixed": {
                        "schema": { "type": "array", "prefixItems": [{ "type": "array", "prefixItems": [{ "type": "string" }, { "type": "string", "format": "date-time" }] }] },
                        "prefixEncoding": [{ "contentType": "multipart/mixed", "prefixEncoding": [{}, {}] }]
                    } } },
                    "responses": { "204": { "description": "accepted" } }
                } }
            }
        });
        let (_files, diagnostics, has_errors) = compile_document(document, |config| {
            config.types.date_time = DateTimeRepresentation::Date;
        });
        assert!(has_errors);
        let mut refused = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == "OASTS4302")
            .map(|diagnostic| {
                (
                    diagnostic
                        .json_pointer
                        .as_deref()
                        .unwrap_or_default()
                        .to_owned(),
                    diagnostic.message.clone(),
                )
            })
            .collect::<Vec<_>>();
        refused.sort_unstable();
        let reason = "applies a date/time conversion its encoder does not carry through; set the representation back to string";
        assert_eq!(
            refused,
            vec![
                (
                    "/paths/~1bundle/post/requestBody/content/multipart~1mixed/schema/prefixItems/0".to_owned(),
                    format!("request body 'multipart/mixed' is encoded by position, and part 0 {reason}"),
                ),
                (
                    "/paths/~1form/post/requestBody/content/multipart~1form-data/schema/items/properties/when".to_owned(),
                    format!("request body 'multipart/form-data' is encoded by position, and every part past the prefix {reason}"),
                ),
                (
                    "/paths/~1form/post/requestBody/content/multipart~1form-data/schema/prefixItems/0/properties/at".to_owned(),
                    format!("request body 'multipart/form-data' is encoded by position, and part 0 {reason}"),
                ),
            ]
        );
    }

    #[test]
    fn a_converting_nested_part_of_a_body_encoded_by_name_is_refused() {
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "paths": { "/upload": { "post": {
                "operationId": "upload",
                "requestBody": { "required": true, "content": { "multipart/form-data": {
                    "schema": { "type": "object", "properties": {
                        "stamps": { "type": "array", "prefixItems": [{ "type": "string", "format": "date-time" }] },
                        "notes": { "type": "array", "prefixItems": [{ "type": "string" }] }
                    } },
                    "encoding": {
                        "stamps": { "contentType": "multipart/mixed", "prefixEncoding": [{}] },
                        "notes": { "contentType": "multipart/mixed", "prefixEncoding": [{}] }
                    }
                } } },
                "responses": { "204": { "description": "accepted" } }
            } } }
        });
        let (_files, diagnostics, has_errors) = compile_document(document, |config| {
            config.types.date_time = DateTimeRepresentation::Date;
        });
        assert!(has_errors);
        let refused = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == "OASTS4302")
            .map(|diagnostic| {
                (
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
            refused,
            vec![(
                "/paths/~1upload/post/requestBody/content/multipart~1form-data/schema/properties/stamps".to_owned(),
                "multipart field 'stamps' is a nested multipart part that applies a date/time conversion its encoder does not carry through; set the representation back to string".to_owned(),
            )]
        );
    }

    #[test]
    fn a_sequential_request_body_refuses_an_int64_item_it_cannot_frame() {
        // Only the int64 values of a JSON item or of an event's JSON data are converted before framing, so an item that also carries a date/time value, or a text event's int64 field, is refused.
        let int64 = json!({ "type": "object", "properties": {
            "n": { "type": "integer", "format": "int64" },
            "at": { "type": "string", "format": "date-time" }
        } });
        let date_time = |media: &str, framing: &str| {
            format!(
                "request body '{media}': the item schema applies a date/time transform, but {framing}; set the representation back to string"
            )
        };
        for (media, item, message) in [
            (
                "application/jsonl",
                int64.clone(),
                date_time(
                    "application/jsonl",
                    "each item is framed with JSON.stringify after a codec that converts only its int64 values",
                ),
            ),
            (
                "application/json-seq",
                int64.clone(),
                date_time(
                    "application/json-seq",
                    "each item is framed with JSON.stringify after a codec that converts only its int64 values",
                ),
            ),
            (
                "text/event-stream",
                json!({ "type": "object", "properties": { "data": {
                    "type": "string",
                    "contentMediaType": "application/json",
                    "contentSchema": int64
                } } }),
                date_time(
                    "text/event-stream",
                    "each event's data is framed with JSON.stringify after a codec that converts only its int64 values",
                ),
            ),
            (
                "text/event-stream",
                json!({ "type": "object", "properties": {
                    "data": { "type": "string" },
                    "retry": { "type": "integer", "format": "int64" }
                } }),
                "request body 'text/event-stream': the item schema applies an int64 transform to the event's data, event or retry field, but each event is framed from its data, event, id and retry fields as text, where data and event are strings and retry a safe integer; set the integer representation back to number".to_owned(),
            ),
        ] {
            let document = json!({
                "openapi": "3.2.0",
                "info": { "title": "t", "version": "1" },
                "paths": { "/upload": { "post": {
                    "operationId": "upload",
                    "requestBody": { "required": true, "content": { media: { "itemSchema": item } } },
                    "responses": { "204": { "description": "accepted" } }
                } } }
            });
            let (_files, diagnostics, has_errors) = compile_document(document, |config| {
                config.types.integer = IntegerRepresentation::Bigint;
                config.types.date_time = DateTimeRepresentation::Date;
            });
            assert!(has_errors, "{media}");
            let refused = diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.code == "OASTS4302")
                .map(|diagnostic| diagnostic.message.as_str())
                .collect::<Vec<_>>();
            assert_eq!(refused, [message.as_str()], "{media}");
        }
    }

    fn text_event_document(components: Value, item: Value) -> Value {
        json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "components": { "schemas": components },
            "paths": { "/events": { "post": {
                "operationId": "sendEvents",
                "requestBody": { "required": true, "content": { "text/event-stream": { "itemSchema": item } } },
                "responses": { "204": { "description": "accepted" } }
            } } }
        })
    }

    fn text_event_refusals(document: Value) -> Vec<String> {
        let (_files, diagnostics, _has_errors) = compile_document(document, |config| {
            config.types.integer = IntegerRepresentation::Bigint;
            config.types.date_time = DateTimeRepresentation::Date;
        });
        diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == "OASTS4302")
            .map(|diagnostic| diagnostic.message.clone())
            .collect()
    }

    #[test]
    fn a_text_event_sends_an_int64_id_as_its_digits_typed_as_a_bigint() {
        let int64 = json!({ "type": "integer", "format": "int64" });
        let (files, diagnostics, has_errors) = compile_document(
            text_event_document(
                json!({}),
                json!({ "type": "object", "required": ["data"], "properties": {
                    "data": { "type": "string" },
                    "id": int64
                } }),
            ),
            |config| config.types.integer = IntegerRepresentation::Bigint,
        );
        assert!(!has_errors, "{diagnostics:#?}");
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let item = "({\n    data: string;\n    id?: bigint;\n  }) & { data: string; event?: string; id?: string | number | boolean | bigint; retry?: number }";
        let types = &files
            .iter()
            .find(|file| file.relative_path == "types/operations/sendevents.ts")
            .expect("operation types")
            .content;
        assert!(
            types.contains(&format!(
                "  body: ReadableStream<Uint8Array> | AsyncIterable<{item}> | Iterable<{item}>;"
            )),
            "{types}"
        );
        let client = &files
            .iter()
            .find(|file| file.relative_path == "client/operations/sendevents.ts")
            .expect("operation client")
            .content;
        assert!(
            client.contains(&format!(
                "  body: ReadableStream<Uint8Array> | AsyncIterable<{item}> | Iterable<{item}>"
            )),
            "{client}"
        );
        assert!(
            client.contains("  body: iterableBody(\"text/event-stream\", encodeSseTextEvents),\n"),
            "{client}"
        );
    }

    #[test]
    fn a_text_event_lifts_an_int64_id_declared_through_a_ref_or_a_composition() {
        let id = json!({ "type": "integer", "format": "int64" });
        let event = json!({ "type": "object", "required": ["data"], "properties": {
            "data": { "type": "string" },
            "id": { "type": "integer", "format": "int64" }
        } });
        for (name, components, item) in [
            (
                "ref",
                json!({ "Event": event }),
                json!({ "$ref": "#/components/schemas/Event" }),
            ),
            (
                "allOf",
                json!({ "Event": event }),
                json!({ "allOf": [
                    { "$ref": "#/components/schemas/Event" },
                    { "type": "object", "properties": { "event": { "type": "string" } } }
                ] }),
            ),
            (
                "oneOf",
                json!({}),
                json!({ "oneOf": [
                    { "type": "object", "required": ["data"], "properties": { "data": { "type": "string" }, "id": id } },
                    { "type": "object", "required": ["data"], "properties": { "data": { "type": "string" }, "id": id, "event": { "type": "string" } } }
                ] }),
            ),
            (
                "a leaf branch",
                json!({}),
                json!({ "oneOf": [
                    { "type": "string" },
                    event
                ] }),
            ),
            (
                "a ref cycle",
                json!({ "Event": { "allOf": [
                    { "$ref": "#/components/schemas/Event" },
                    event
                ] } }),
                json!({ "$ref": "#/components/schemas/Event" }),
            ),
            (
                "a dropped property",
                json!({}),
                json!({ "type": "object", "required": ["data"], "properties": {
                    "data": { "type": "string" },
                    "extra": { "type": "integer", "format": "int64" }
                } }),
            ),
        ] {
            let (files, diagnostics, has_errors) =
                compile_document(text_event_document(components, item), |config| {
                    config.types.integer = IntegerRepresentation::Bigint
                });
            assert!(!has_errors, "{name}: {diagnostics:#?}");
            assert!(diagnostics.is_empty(), "{name}: {diagnostics:#?}");
            let client = &files
                .iter()
                .find(|file| file.relative_path == "client/operations/sendevents.ts")
                .expect("operation client")
                .content;
            assert!(
                client.contains(
                    "  body: iterableBody(\"text/event-stream\", encodeSseTextEvents),\n"
                ),
                "{name}: {client}"
            );
            if name == "ref" {
                let types = &files
                    .iter()
                    .find(|file| file.relative_path == "types/operations/sendevents.ts")
                    .expect("operation types")
                    .content;
                assert!(
                    types.contains("import type { Event } from \"../components/event.js\";")
                        && types.contains("AsyncIterable<(Event) & { data: string; event?: string; id?: string | number | boolean | bigint; retry?: number }>"),
                    "{types}"
                );
            }
        }
    }

    #[test]
    fn a_text_event_still_refuses_an_int64_its_data_event_or_retry_field_reaches() {
        let int64 = json!({ "type": "integer", "format": "int64" });
        let refusal = "request body 'text/event-stream': the item schema applies an int64 transform to the event's data, event or retry field, but each event is framed from its data, event, id and retry fields as text, where data and event are strings and retry a safe integer; set the integer representation back to number";
        for (name, components, item) in [
            (
                "data",
                json!({}),
                json!({ "type": "object", "required": ["data"], "properties": { "data": int64 } }),
            ),
            (
                "retry",
                json!({}),
                json!({ "type": "object", "required": ["data"], "properties": {
                    "data": { "type": "string" },
                    "id": int64,
                    "retry": int64
                } }),
            ),
            (
                "event",
                json!({}),
                json!({ "type": "object", "required": ["data"], "properties": {
                    "data": { "type": "string" },
                    "event": int64
                } }),
            ),
            (
                "retry under a ref",
                json!({ "Event": { "type": "object", "required": ["data"], "properties": {
                    "data": { "type": "string" },
                    "retry": int64
                } } }),
                json!({ "$ref": "#/components/schemas/Event" }),
            ),
            (
                "retry under allOf",
                json!({}),
                json!({ "allOf": [
                    { "type": "object", "required": ["data"], "properties": { "data": { "type": "string" } } },
                    { "type": "object", "properties": { "retry": int64 } }
                ] }),
            ),
            (
                "retry in one oneOf branch",
                json!({}),
                json!({ "oneOf": [
                    { "type": "object", "required": ["data"], "properties": { "data": { "type": "string" }, "id": int64 } },
                    { "type": "object", "required": ["data"], "properties": { "data": { "type": "string" }, "retry": int64 } }
                ] }),
            ),
        ] {
            assert_eq!(
                text_event_refusals(text_event_document(components, item)),
                [refusal],
                "{name}"
            );
        }
    }

    #[test]
    fn a_text_event_with_a_date_time_field_refuses_an_int64_id_but_not_a_date_time_alone() {
        let id = json!({ "type": "integer", "format": "int64" });
        let at = json!({ "type": "string", "format": "date-time" });
        let date_time = "request body 'text/event-stream': the item schema applies a date/time transform, but each event is framed from its data, event, id and retry fields as text, where data and event are strings and retry a safe integer; set the representation back to string";
        assert_eq!(
            text_event_refusals(text_event_document(
                json!({}),
                json!({ "type": "object", "required": ["data"], "properties": {
                    "data": { "type": "string" },
                    "id": id,
                    "at": at
                } }),
            )),
            [date_time]
        );
        assert_eq!(
            text_event_refusals(text_event_document(
                json!({}),
                json!({ "type": "object", "required": ["data"], "properties": {
                    "data": { "type": "string" },
                    "at": at
                } }),
            )),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_text_event_refuses_nothing_under_the_number_representation() {
        let (_files, diagnostics, has_errors) = compile_document(
            text_event_document(
                json!({}),
                json!({ "type": "object", "required": ["data"], "properties": {
                    "data": { "type": "string" },
                    "id": { "type": "integer", "format": "int64" },
                    "retry": { "type": "integer", "format": "int64" }
                } }),
            ),
            |_config| {},
        );
        assert!(!has_errors, "{diagnostics:#?}");
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    }
}

#[cfg(test)]
mod slot_codec_tests {
    use serde_json::{Value, json};

    use super::tests::compile_document;
    use crate::config::{DateTimeRepresentation, IntegerRepresentation, ResolvedConfig};
    use crate::emit::GeneratedFile;

    fn bigint_mode(config: &mut ResolvedConfig) {
        config.types.integer = IntegerRepresentation::Bigint;
    }

    fn date_mode(config: &mut ResolvedConfig) {
        config.types.date_time = DateTimeRepresentation::Date;
    }

    fn file<'files>(files: &'files [GeneratedFile], path: &str) -> &'files str {
        let found = files.iter().find(|file| file.relative_path == path);
        assert!(found.is_some(), "{path} is emitted");
        found.map_or("", |file| file.content.as_str())
    }

    fn post(operation_id: &str, content: Value) -> Value {
        json!({ "post": {
            "operationId": operation_id,
            "requestBody": { "required": true, "content": content },
            "responses": { "204": { "description": "ok" } }
        } })
    }

    /// Every request position whose part or item gets its own codec, each reaching an int64 and nothing else a codec converts.
    fn slot_document() -> Value {
        let counter = json!({ "type": "object", "properties": { "n": { "type": "integer", "format": "int64" } } });
        let int64 = json!({ "type": "integer", "format": "int64" });
        let choice = json!({ "anyOf": [int64, { "$ref": "#/components/schemas/Counter" }] });
        json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "components": { "schemas": { "Counter": counter } },
            "paths": {
                "/named": post("postNamed", json!({ "multipart/form-data": {
                    "schema": { "type": "object", "properties": {
                        "meta": counter,
                        "id": { "anyOf": [int64, counter] },
                        "listed": choice,
                        "ids": { "type": "array", "items": choice },
                        "inner": { "type": "object", "properties": { "a": counter, "t": int64 } },
                        "pos": { "type": "array", "prefixItems": [{ "$ref": "#/components/schemas/Counter" }, int64] }
                    } },
                    "encoding": {
                        "listed": { "contentType": "application/json, text/plain" },
                        "inner": { "contentType": "multipart/form-data", "encoding": { "a": { "contentType": "application/json" } } },
                        "pos": { "contentType": "multipart/mixed", "prefixEncoding": [
                            { "contentType": "application/json" },
                            { "contentType": "text/plain" }
                        ] }
                    }
                } })),
                "/pos": post("postPos", json!({ "multipart/mixed": {
                    "schema": { "type": "array", "prefixItems": [counter, int64], "items": counter }
                } })),
                "/form": post("postForm", json!({ "multipart/form-data": {
                    "schema": { "type": "array", "prefixItems": [{
                        "type": "object",
                        "required": ["doc"],
                        "properties": { "doc": { "$ref": "#/components/schemas/Counter" } }
                    }] }
                } })),
                "/stream": post("postStream", json!({ "multipart/mixed": { "itemSchema": counter } })),
                "/lines": post("postLines", json!({
                    "application/jsonl": { "itemSchema": counter },
                    "application/json-seq": { "itemSchema": { "$ref": "#/components/schemas/Counter" } }
                })),
                "/events": post("postEvents", json!({ "text/event-stream": { "itemSchema": {
                    "type": "object",
                    "properties": { "data": {
                        "type": "string",
                        "contentMediaType": "application/json",
                        "contentSchema": { "$ref": "#/components/schemas/Counter" }
                    } }
                } } }))
            }
        })
    }

    #[test]
    fn every_int64_part_or_item_the_operation_encoder_skips_gets_its_own_codec() {
        let (files, diagnostics, has_errors) = compile_document(slot_document(), bigint_mode);
        assert!(!has_errors, "{diagnostics:#?}");
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");

        let named = file(&files, "client/operations/postnamed.ts");
        for expected in [
            "import { encodePostNamedInput, encodePostNamedInputPart0, encodePostNamedInputPart1, encodePostNamedInputPart2, encodePostNamedInputPart3, encodePostNamedInputPart4 } from \"../transform/operations/postnamed.js\";\n",
            // A part sent by its value: the pair is its schema's, on each axis.
            "export type PostNamedInputPart0 = bigint | {\n  n?: bigint;\n};\n",
            "export type PostNamedInputPart0Wire = number | bigint | { readonly rawJSON: string } | {\n  n?: number | bigint | { readonly rawJSON: string };\n};\n",
            // A field repeated by name is sent one part per item, so its pair is the item's.
            "export type PostNamedInputPart2 = bigint | Counter;\n",
            "export type PostNamedInputPart2Wire = number | bigint | { readonly rawJSON: string } | CounterWire;\n",
            "export type PostNamedInputPart3 = {\n  n?: bigint;\n};\n",
            "export type PostNamedInputPart4 = Counter;\n",
            "export type PostNamedInputPart4Wire = CounterWire;\n",
            // A field whose media are all JSON keeps converting through the operation encoder, and renders no member.
            "    { name: \"meta\", required: false, repeated: false, wrapper: false, payload: \"json\", contentType: { kind: \"fixed\", value: \"application/json\" }, filename: false },\n",
            "    { name: \"id\", required: false, repeated: false, wrapper: false, payload: \"text\", contentType: { kind: \"by-value\", text: \"text/plain\", json: \"application/json\" }, filename: false, encode: encodePostNamedInputPart0 },\n",
            "    { name: \"listed\", required: false, repeated: false, wrapper: true, payload: \"json\", contentType: { kind: \"selected\", admitted: [\"application/json\", \"text/plain\"] }, payloads: [\"json\", \"text\"], filename: false, encode: encodePostNamedInputPart1 },\n",
            "    { name: \"ids\", required: false, repeated: true, wrapper: false, payload: \"text\", contentType: { kind: \"by-value\", text: \"text/plain\", json: \"application/json\" }, filename: false, encode: encodePostNamedInputPart2 },\n",
            // Inside a nested part, each JSON field or slot carries its codec and a text one none.
            "    { name: \"inner\", required: false, repeated: false, wrapper: false, payload: \"multipart\", contentType: { kind: \"fixed\", value: \"multipart/form-data\" }, filename: false, nested: [{ name: \"a\", required: false, repeated: false, wrapper: false, payload: \"json\", contentType: { kind: \"fixed\", value: \"application/json\" }, filename: false, encode: encodePostNamedInputPart3 }, { name: \"t\", required: false, repeated: false, wrapper: false, payload: \"text\", contentType: { kind: \"fixed\", value: \"text/plain\" }, filename: false }] },\n",
            "    { name: \"pos\", required: false, repeated: false, wrapper: false, payload: \"multipart\", contentType: { kind: \"fixed\", value: \"multipart/mixed\" }, filename: false, nested: { prefix: [{ naming: { kind: \"unnamed\" }, payload: \"json\", contentType: { kind: \"fixed\", value: \"application/json\" }, wrapper: false, encode: encodePostNamedInputPart4 }, { naming: { kind: \"unnamed\" }, payload: \"text\", contentType: { kind: \"fixed\", value: \"text/plain\" }, wrapper: false }], rest: null, required: 2 } },\n",
            // A field the operation encoder does not convert keeps its application type on the wire axis.
            "export type PostNamedInputWire = {\n  body: {\n    meta?: {\n      n?: number | bigint | { readonly rawJSON: string };\n    };\n    id?: bigint | {\n      n?: bigint;\n    };\n",
        ] {
            assert!(named.contains(expected), "{expected}\n{named}");
        }
        let named_codecs = file(&files, "client/transform/operations/postnamed.ts");
        for expected in [
            "import type { PostNamedInput, PostNamedInputPart0, PostNamedInputPart0Wire, PostNamedInputPart1, PostNamedInputPart1Wire, PostNamedInputPart2, PostNamedInputPart2Wire, PostNamedInputPart3, PostNamedInputPart3Wire, PostNamedInputPart4, PostNamedInputPart4Wire, PostNamedInputWire } from \"../../operations/postnamed.js\";\n",
            "export function encodePostNamedInputPart0(value: PostNamedInputPart0, path: ApplicationPath = []): PostNamedInputPart0Wire {\n  return guarded(() => (typeof value === \"bigint\" ? encodeInt64(value, P2, path) : (typeof value === \"object\" && value !== null && !Array.isArray(value)) ? {\n    ...omit(value, \"n\"),\n    ...(value.n === undefined ? {} : { n: encodeInt64(value.n, P3, pushPath(path, \"n\")) }),\n  } : value), \"request\", P4);\n}\n",
            "export function encodePostNamedInputPart2(value: PostNamedInputPart2, path: ApplicationPath = []): PostNamedInputPart2Wire {\n  return guarded(() => (typeof value === \"bigint\" ? encodeInt64(value, P7, path) : (typeof value === \"object\" && value !== null && !Array.isArray(value)) ? encodeCounter(value, path) : value), \"request\", P8);\n}\n",
            "export function encodePostNamedInputPart4(value: PostNamedInputPart4, path: ApplicationPath = []): PostNamedInputPart4Wire {\n  return guarded(() => (encodeCounter(value, path)), \"request\", P11);\n}\n",
        ] {
            assert!(
                named_codecs.contains(expected),
                "{expected}\n{named_codecs}"
            );
        }
        // The operation encoder no longer walks into the fields their own codecs convert.
        assert!(!named_codecs.contains("value.body.inner"), "{named_codecs}");
        assert!(!named_codecs.contains("value.body.id"), "{named_codecs}");

        // A body encoded by position has no operation encoder, so its module holds only part codecs.
        let positional = file(&files, "client/operations/postpos.ts");
        assert!(
            positional.contains("    prefix: [\n      { naming: { kind: \"unnamed\" }, payload: \"json\", contentType: { kind: \"fixed\", value: \"application/json\" }, wrapper: false, encode: encodePostPosInputPart0 },\n      { naming: { kind: \"unnamed\" }, payload: \"text\", contentType: { kind: \"fixed\", value: \"text/plain\" }, wrapper: false },\n    ],\n    rest: { naming: { kind: \"unnamed\" }, payload: \"json\", contentType: { kind: \"fixed\", value: \"application/json\" }, wrapper: false, encode: encodePostPosInputPart1 },\n"),
            "{positional}"
        );
        let positional_codecs = file(&files, "client/transform/operations/postpos.ts");
        assert!(
            positional_codecs.contains("export function encodePostPosInputPart1(value: PostPosInputPart1, path: ApplicationPath = []): PostPosInputPart1Wire {\n  return guarded(() => ({\n    ...omit(value, \"n\"),\n    ...(value.n === undefined ? {} : { n: encodeInt64(value.n, P2, pushPath(path, \"n\")) }),\n  }), \"request\", P3);\n}\n"),
            "{positional_codecs}"
        );
        assert!(
            !positional_codecs.contains("encodePostPosInput("),
            "{positional_codecs}"
        );

        // A named slot of array-modelled form data converts its member's value.
        let form = file(&files, "client/operations/postform.ts");
        assert!(
            form.contains("export type PostFormInputPart0 = Counter;\n"),
            "{form}"
        );
        assert!(
            form.contains("      { naming: { kind: \"named\", name: \"doc\" }, payload: \"json\", contentType: { kind: \"fixed\", value: \"application/json\" }, wrapper: false, encode: encodePostFormInputPart0 },\n"),
            "{form}"
        );

        let stream = file(&files, "client/operations/poststream.ts");
        assert!(
            stream.contains("multipartStreamBody(\"multipart/mixed\", { naming: { kind: \"unnamed\" }, payload: \"json\", contentType: { kind: \"fixed\", value: \"application/json\" }, wrapper: false, encode: encodePostStreamInputPart0 }, encodeMultipartStream)"),
            "{stream}"
        );

        // Each discriminated arm numbers its item codec in plan order, and the item is typed on the application axis.
        let lines = file(&files, "client/operations/postlines.ts");
        for expected in [
            "    [\"application/json-seq\", iterableBody(\"application/json-seq\", encodeJsonSeq, encodePostLinesInputItem0)],\n",
            "    [\"application/jsonl\", iterableBody(\"application/jsonl\", encodeJsonLines, encodePostLinesInputItem1)],\n",
            "body: ReadableStream<Uint8Array> | AsyncIterable<Counter> | Iterable<Counter> }",
            "export type PostLinesInputItem0 = Counter;\n",
            "export type PostLinesInputItem0Wire = CounterWire;\n",
            "export type PostLinesInputItem1Wire = {\n  n?: number | bigint | { readonly rawJSON: string };\n};\n",
        ] {
            assert!(lines.contains(expected), "{expected}\n{lines}");
        }
        assert!(
            file(&files, "types/operations/postlines.ts").contains(
                "  body: ReadableStream<Uint8Array> | AsyncIterable<{\n    n?: bigint;\n  }> | Iterable<{\n    n?: bigint;\n  }>;\n"
            ),
            "{}",
            file(&files, "types/operations/postlines.ts")
        );
        assert!(
            file(&files, "client/transform/operations/postlines.ts").contains("export function encodePostLinesInputItem0(value: PostLinesInputItem0, path: ApplicationPath = []): PostLinesInputItem0Wire {\n  return guarded(() => (encodeCounter(value, path)), \"request\", P0);\n}\n"),
            "{}",
            file(&files, "client/transform/operations/postlines.ts")
        );

        // An event's codec converts its data.
        let events = file(&files, "client/operations/postevents.ts");
        for expected in [
            "iterableBody(\"text/event-stream\", encodeSseEvents, encodePostEventsInputEvent0)",
            "export type PostEventsInputEvent0 = Counter;\n",
            "export type PostEventsInputEvent0Wire = CounterWire;\n",
            "AsyncIterable<SseEvent<Counter>> | Iterable<SseEvent<Counter>>",
        ] {
            assert!(events.contains(expected), "{expected}\n{events}");
        }
    }

    #[test]
    fn no_part_or_item_codec_is_planned_where_no_int64_is_converted() {
        for mode in [
            (|_: &mut ResolvedConfig| {}) as fn(&mut ResolvedConfig),
            date_mode,
        ] {
            let (files, diagnostics, has_errors) = compile_document(slot_document(), mode);
            assert!(!has_errors, "{diagnostics:#?}");
            for file in files
                .iter()
                .filter(|file| file.relative_path.starts_with("client/"))
            {
                assert!(!file.content.contains("encode: encode"), "{}", file.content);
                assert!(!file.content.contains("InputPart"), "{}", file.content);
            }
            assert!(
                file(&files, "client/operations/postlines.ts")
                    .contains("iterableBody(\"application/jsonl\", encodeJsonLines)]"),
            );
            assert!(
                file(&files, "client/operations/postevents.ts")
                    .contains("iterableBody(\"text/event-stream\", encodeSseEvents),\n"),
            );
        }
    }

    #[test]
    fn a_styled_int64_part_is_written_as_text_and_plans_no_codec() {
        let int64 = json!({ "type": "integer", "format": "int64" });
        let counter = json!({ "type": "object", "properties": { "n": int64 } });
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "paths": { "/styled": post("postStyled", json!({ "multipart/form-data": {
                "schema": { "type": "object", "properties": {
                    "inner": { "type": "object", "properties": {
                        "a": counter,
                        "id": int64,
                        "ids": { "type": "array", "items": int64 }
                    } }
                } },
                "encoding": { "inner": {
                    "contentType": "multipart/form-data",
                    "encoding": {
                        "a": { "contentType": "application/json" },
                        "id": { "style": "form" },
                        "ids": { "style": "form" }
                    }
                } }
            } })) }
        });
        let (files, diagnostics, has_errors) = compile_document(document, bigint_mode);
        assert!(!has_errors, "{diagnostics:#?}");
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let client = file(&files, "client/operations/poststyled.ts");
        assert!(
            client.contains("nested: [{ name: \"a\", required: false, repeated: false, wrapper: false, payload: \"json\", contentType: { kind: \"fixed\", value: \"application/json\" }, filename: false, encode: encodePostStyledInputPart0 }, { name: \"id\", required: false, repeated: false, wrapper: false, payload: \"text\", contentType: { kind: \"none\" }, filename: false }, { name: \"ids\", required: false, repeated: true, wrapper: false, payload: \"text\", contentType: { kind: \"none\" }, filename: false }] },\n"),
            "{client}"
        );
        assert!(!client.contains("InputPart1"), "{client}");
    }

    #[test]
    fn a_date_time_only_mixed_part_or_sequence_item_still_generates() {
        let date = json!({ "type": "string", "format": "date-time" });
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/named": post("postNamed", json!({ "multipart/form-data": {
                    "schema": { "type": "object", "properties": {
                        "at": { "anyOf": [date, { "type": "object", "properties": { "at": date } }] }
                    } }
                } })),
                "/lines": post("postLines", json!({ "application/jsonl": {
                    "itemSchema": { "type": "object", "properties": { "at": date } }
                } }))
            }
        });
        let (files, diagnostics, has_errors) = compile_document(document, |config| {
            date_mode(config);
            bigint_mode(config);
        });
        assert!(!has_errors, "{diagnostics:#?}");
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        // The item converts nothing, so it keeps its wire type.
        let lines = file(&files, "client/operations/postlines.ts");
        assert!(
            lines.contains("AsyncIterable<{\n    at?: string;\n  }>"),
            "{lines}"
        );
        assert!(
            lines.contains("iterableBody(\"application/jsonl\", encodeJsonLines)"),
            "{lines}"
        );
        assert!(
            !file(&files, "client/operations/postnamed.ts").contains("encode: encode"),
            "{}",
            file(&files, "client/operations/postnamed.ts")
        );
    }

    #[test]
    fn a_nullable_slot_types_its_wire_side_with_the_null_its_codec_returns() {
        let int64 = json!({ "type": "integer", "format": "int64" });
        let nullable = json!({ "type": ["integer", "null"], "format": "int64" });
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/pos": post("postPos", json!({ "multipart/mixed": {
                    "schema": { "type": "array", "prefixItems": [int64], "items": nullable },
                    "prefixEncoding": [{ "contentType": "application/json" }],
                    "itemEncoding": { "contentType": "application/json" }
                } })),
                "/str": post("postStr", json!({ "multipart/mixed": {
                    "itemSchema": nullable,
                    "itemEncoding": { "contentType": "application/json" }
                } })),
                "/obj": post("postObj", json!({ "multipart/mixed": {
                    "itemSchema": { "type": ["object", "null"], "properties": { "id": int64 } }
                } }))
            }
        });
        let (files, diagnostics, has_errors) = compile_document(document, bigint_mode);
        assert!(!has_errors, "{diagnostics:#?}");
        // The runtime refuses a null part before its codec runs, so the application side keeps excluding it, while the codec's own walk returns the null its schema admits.
        let positional = file(&files, "client/operations/postpos.ts");
        for expected in [
            "export type PostPosInputPart0 = bigint;\n",
            "export type PostPosInputPart0Wire = number | bigint | { readonly rawJSON: string };\n",
            "export type PostPosInputPart1 = NonNullable<bigint | null>;\n",
            "export type PostPosInputPart1Wire = number | bigint | { readonly rawJSON: string } | null;\n",
        ] {
            assert!(positional.contains(expected), "{expected}\n{positional}");
        }
        let stream = file(&files, "client/operations/poststr.ts");
        for expected in [
            "export type PostStrInputPart0 = NonNullable<bigint | null>;\n",
            "export type PostStrInputPart0Wire = number | bigint | { readonly rawJSON: string } | null;\n",
        ] {
            assert!(stream.contains(expected), "{expected}\n{stream}");
        }
        let object = file(&files, "client/operations/postobj.ts");
        for expected in [
            "export type PostObjInputPart0 = NonNullable<{\n  id?: bigint;\n} | null>;\n",
            "export type PostObjInputPart0Wire = {\n  id?: number | bigint | { readonly rawJSON: string };\n} | null;\n",
        ] {
            assert!(object.contains(expected), "{expected}\n{object}");
        }
        assert!(
            file(&files, "client/transform/operations/postobj.ts").contains(
                "export function encodePostObjInputPart0(value: PostObjInputPart0, path: ApplicationPath = []): PostObjInputPart0Wire {\n  return guarded(() => (value === null ? null : {\n"
            ),
            "{}",
            file(&files, "client/transform/operations/postobj.ts")
        );
    }

    #[test]
    fn a_component_named_like_a_part_pair_is_aliased_in_both_modules() {
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "components": { "schemas": { "PostFormInputPart0": {
                "type": "object",
                "properties": { "n": { "type": "integer", "format": "int64" } }
            } } },
            "paths": { "/form": post("postForm", json!({ "multipart/mixed": {
                "schema": { "type": "array", "prefixItems": [{ "$ref": "#/components/schemas/PostFormInputPart0" }] }
            } })) }
        });
        let (files, diagnostics, has_errors) = compile_document(document, bigint_mode);
        assert!(!has_errors, "{diagnostics:#?}");
        let client = file(&files, "client/operations/postform.ts");
        for expected in [
            "import type { PostFormInputPart0 as PostFormInputPart0Body, PostFormInputPart0Wire as PostFormInputPart0WireBody } from \"../../types/components/postforminputpart0.js\";\n",
            "export type PostFormInputPart0 = PostFormInputPart0Body;\n",
            "export type PostFormInputPart0Wire = PostFormInputPart0WireBody;\n",
        ] {
            assert!(client.contains(expected), "{expected}\n{client}");
        }
        let codecs = file(&files, "client/transform/operations/postform.ts");
        for expected in [
            "import { encodePostFormInputPart0 as encodePostFormInputPart0Body } from \"../components/postforminputpart0.js\";\n",
            "export function encodePostFormInputPart0(value: PostFormInputPart0, path: ApplicationPath = []): PostFormInputPart0Wire {\n  return guarded(() => (encodePostFormInputPart0Body(value, path)), \"request\", P0);\n}\n",
        ] {
            assert!(codecs.contains(expected), "{expected}\n{codecs}");
        }
    }
}

#[cfg(test)]
mod scalar_codec_tests {
    use serde_json::{Value, json};

    use super::tests::{compile_document, notice_document};
    use crate::config::{DateTimeRepresentation, IntegerRepresentation, ResolvedConfig};

    fn bigint_mode(config: &mut ResolvedConfig) {
        config.types.integer = IntegerRepresentation::Bigint;
    }

    fn date_and_bigint_mode(config: &mut ResolvedConfig) {
        config.types.date_time = DateTimeRepresentation::Date;
        bigint_mode(config);
    }

    /// The `Notice` component's codec module, with `notice` declaring `properties`, every one required.
    fn notice_codecs(properties: Value) -> String {
        let required = properties
            .as_object()
            .expect("properties object")
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        let (files, diagnostics, has_errors) = compile_document(
            notice_document(json!({
                "Id": { "type": "integer", "format": "int64" },
                "At": { "type": "string", "format": "date-time" },
                "MaybeId": {
                    "anyOf": [{ "type": "integer", "format": "int64" }, { "type": "boolean" }]
                },
                "MaybeAt": {
                    "anyOf": [{ "type": "string", "format": "date-time" }, { "type": "integer" }]
                },
                "IdOrLabel": {
                    "oneOf": [
                        { "type": "integer", "format": "int64" },
                        {
                            "type": "object",
                            "required": ["label"],
                            "properties": { "label": { "type": "string" } }
                        }
                    ]
                },
                "Notice": { "type": "object", "required": required, "properties": properties }
            })),
            date_and_bigint_mode,
        );
        assert!(!has_errors, "{diagnostics:#?}");
        files
            .into_iter()
            .find(|file| file.relative_path == "client/transform/components/notice.ts")
            .map(|file| file.content)
            .expect("a converting component emits a codec module")
    }

    #[test]
    fn an_all_of_whose_value_may_be_no_object_converts_as_its_converting_branch() {
        let content = notice_codecs(json!({
            "id": { "allOf": [{ "$ref": "#/components/schemas/Id" }] },
            "at": { "allOf": [{ "$ref": "#/components/schemas/At" }] },
            "ids": {
                "allOf": [{ "type": "array", "items": { "$ref": "#/components/schemas/Id" } }]
            },
            "either": {
                "allOf": [{
                    "anyOf": [{ "type": "integer", "format": "int64" }, { "type": "string" }]
                }]
            },
            "twice": {
                "allOf": [
                    { "$ref": "#/components/schemas/Id" },
                    { "$ref": "#/components/schemas/Id" }
                ]
            },
            "mixed": { "allOf": [{ "$ref": "#/components/schemas/IdOrLabel" }] },
            "labelled": {
                "allOf": [
                    { "$ref": "#/components/schemas/IdOrLabel" },
                    { "type": "object", "properties": { "note": { "type": "string" } } }
                ]
            }
        }));

        for line in [
            "    id: decodeId(value.id, pushPath(path, \"id\")),",
            "    at: decodeAt(value.at, pushPath(path, \"at\")),",
            "    ids: value.ids.map((item0, index0) => decodeId(item0, pushPath(pushPath(path, \"ids\"), index0))),",
            "    either: typeof value.either === \"number\" || typeof value.either === \"bigint\" || isRawJsonValue(value.either) ? decodeInt64(value.either, P0, pushPath(path, \"either\")) : value.either,",
            "    twice: decodeId(value.twice, pushPath(path, \"twice\")),",
            "    id: encodeId(value.id, pushPath(path, \"id\")),",
            "    at: encodeAt(value.at, pushPath(path, \"at\")),",
            "    ids: value.ids.map((item0, index0) => encodeId(item0, pushPath(pushPath(path, \"ids\"), index0))),",
            "    either: typeof value.either === \"bigint\" ? encodeInt64(value.either, P0, pushPath(path, \"either\")) : value.either,",
            "    twice: encodeId(value.twice, pushPath(path, \"twice\")),",
            "    id: reviveId(value.id, pushPath(path, \"id\")),",
            "    twice: reviveId(value.twice, pushPath(path, \"twice\")),",
            "    mixed: decodeIdOrLabel(value.mixed, pushPath(path, \"mixed\")),",
            "    mixed: encodeIdOrLabel(value.mixed, pushPath(path, \"mixed\")),",
            "    mixed: reviveIdOrLabel(value.mixed, pushPath(path, \"mixed\")),",
            // A sibling that admits only an object makes the value one, so its keys still merge.
            "      ...decodeIdOrLabel(value.labelled, pushPath(path, \"labelled\")),",
            "      ...encodeIdOrLabel(value.labelled, pushPath(path, \"labelled\")),",
        ] {
            assert!(
                content.lines().any(|emitted| emitted == line),
                "{line}\n{content}"
            );
        }
        for name in ["id", "at", "ids", "either", "twice", "mixed"] {
            assert!(
                !content.contains(&format!("...value.{name},")),
                "{name}\n{content}"
            );
        }
    }

    #[test]
    fn a_kind_dispatched_union_tests_every_value_an_int64_or_nested_branch_holds() {
        let content = notice_codecs(json!({
            "text": { "anyOf": [{ "type": "integer", "format": "int64" }, { "type": "string" }] },
            "entry": {
                "oneOf": [
                    { "type": "integer", "format": "int64" },
                    { "type": "object", "properties": { "a": { "type": "string" } } }
                ]
            },
            "maybeId": {
                "anyOf": [{ "$ref": "#/components/schemas/MaybeId" }, { "type": "string" }]
            },
            "maybeAt": {
                "anyOf": [{ "$ref": "#/components/schemas/MaybeAt" }, { "type": "boolean" }]
            }
        }));

        for line in [
            "    text: typeof value.text === \"number\" || typeof value.text === \"bigint\" || isRawJsonValue(value.text) ? decodeInt64(value.text, P0, pushPath(path, \"text\")) : value.text,",
            "    entry: typeof value.entry === \"number\" || typeof value.entry === \"bigint\" || isRawJsonValue(value.entry) ? decodeInt64(value.entry, P1, pushPath(path, \"entry\")) : value.entry,",
            "    maybeId: typeof value.maybeId === \"boolean\" || typeof value.maybeId === \"number\" || typeof value.maybeId === \"bigint\" || isRawJsonValue(value.maybeId) ? decodeMaybeId(value.maybeId, pushPath(path, \"maybeId\")) : value.maybeId,",
            "    maybeAt: typeof value.maybeAt === \"number\" || typeof value.maybeAt === \"string\" ? decodeMaybeAt(value.maybeAt, pushPath(path, \"maybeAt\")) : value.maybeAt,",
            "    text: typeof value.text === \"bigint\" ? encodeInt64(value.text, P0, pushPath(path, \"text\")) : value.text,",
            "    maybeId: typeof value.maybeId === \"boolean\" || typeof value.maybeId === \"number\" || typeof value.maybeId === \"bigint\" ? encodeMaybeId(value.maybeId, pushPath(path, \"maybeId\")) : value.maybeId,",
            "    maybeAt: typeof value.maybeAt === \"number\" || typeof value.maybeAt === \"string\" || value.maybeAt instanceof Date ? encodeMaybeAt(value.maybeAt, pushPath(path, \"maybeAt\")) : value.maybeAt,",
            "    text: typeof value.text === \"number\" ? losslessInt64(pushPath(path, \"text\")) : value.text,",
            "    maybeId: typeof value.maybeId === \"boolean\" || typeof value.maybeId === \"number\" ? reviveMaybeId(value.maybeId, pushPath(path, \"maybeId\")) : value.maybeId,",
        ] {
            assert!(
                content.lines().any(|emitted| emitted == line),
                "{line}\n{content}"
            );
        }
        assert!(
            content.contains(
                "import { decodeInt64, encodeDateTimeDate, encodeInt64, isRawJsonValue, losslessInt64, pushPath } from \"../runtime.js\";"
            ),
            "{content}"
        );
    }

    #[test]
    fn a_reviver_reading_its_int64_by_path_alone_marks_its_value_parameter_unused() {
        let (files, diagnostics, has_errors) = compile_document(
            json!({
                "openapi": "3.1.0",
                "info": { "title": "t", "version": "1" },
                "paths": {
                    "/p": {
                        "get": {
                            "operationId": "probe",
                            "responses": {
                                "200": {
                                    "description": "ok",
                                    "content": {
                                        "application/json": {
                                            "schema": { "type": "integer", "format": "int64" }
                                        }
                                    }
                                },
                                "201": {
                                    "description": "ok",
                                    "content": {
                                        "application/json": {
                                            "schema": { "$ref": "#/components/schemas/Id" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                },
                "components": {
                    "schemas": {
                        "Id": { "type": "integer", "format": "int64" },
                        "NullableId": { "type": ["integer", "null"], "format": "int64" }
                    }
                }
            }),
            bigint_mode,
        );
        assert!(!has_errors, "{diagnostics:#?}");
        let file = |path: &str| {
            files
                .iter()
                .find(|file| file.relative_path == path)
                .map(|file| file.content.as_str())
                .expect(path)
        };
        for (path, signature) in [
            (
                "client/transform/components/id.ts",
                "export function reviveId(_value: IdWire, path: ApplicationPath = []): IdWire {",
            ),
            (
                "client/transform/operations/probe.ts",
                "export function reviveProbeResponse200(_value: ProbeResponse200Wire, lossless: unknown, path: ApplicationPath = []): ProbeResponse200Wire {",
            ),
            (
                "client/transform/operations/probe.ts",
                "export function reviveProbeResponse201(value: ProbeResponse201Wire, lossless: unknown, path: ApplicationPath = []): ProbeResponse201Wire {",
            ),
            (
                "client/transform/components/nullableid.ts",
                "export function reviveNullableId(value: NullableIdWire, path: ApplicationPath = []): NullableIdWire {",
            ),
        ] {
            let content = file(path);
            assert!(
                content.lines().any(|line| line == signature),
                "{signature}\n{content}"
            );
        }
    }

    #[test]
    fn a_revive_callback_reading_its_int64_by_path_alone_marks_its_element_unused() {
        let int64 = json!({ "type": "integer", "format": "int64" });
        let (files, diagnostics, has_errors) = compile_document(
            notice_document(json!({
                "Notice": {
                    "type": "object",
                    "required": ["ids", "map", "pairs", "objs"],
                    "properties": {
                        "ids": { "type": "array", "items": int64 },
                        "map": { "type": "object", "additionalProperties": int64 },
                        "pairs": {
                            "type": "array",
                            "prefixItems": [{ "type": "string" }],
                            "items": int64
                        },
                        "objs": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "required": ["n"],
                                "properties": { "n": int64 }
                            }
                        }
                    }
                }
            })),
            bigint_mode,
        );
        assert!(!has_errors, "{diagnostics:#?}");
        let content = files
            .into_iter()
            .find(|file| file.relative_path == "client/transform/components/notice.ts")
            .map(|file| file.content)
            .expect("a converting component emits a codec module");
        for line in [
            "    ids: value.ids.map((_item0, index0) => losslessInt64(pushPath(pushPath(path, \"ids\"), index0))),",
            "    map: Object.fromEntries(Object.entries(value.map).map(([key0]) => [key0, losslessInt64(pushPath(pushPath(path, \"map\"), key0))] as const)),",
            "    pairs: [value.pairs[0], ...value.pairs.slice(1).map((_item0, index0) => losslessInt64(pushPath(pushPath(path, \"pairs\"), index0 + 1)))],",
            // Callbacks that read their element keep its name.
            "    objs: value.objs.map((item0, index0) => ({",
            "    ids: value.ids.map((item0, index0) => decodeInt64(item0, P0, pushPath(pushPath(path, \"ids\"), index0))),",
            "    map: Object.fromEntries(Object.entries(value.map).map(([key0, entry0]) => [key0, decodeInt64(entry0, P1, pushPath(pushPath(path, \"map\"), key0))] as const)),",
        ] {
            assert!(
                content.lines().any(|emitted| emitted == line),
                "{line}\n{content}"
            );
        }
    }

    #[test]
    fn a_parameter_is_read_only_where_its_own_identifier_is() {
        for (expression, name, read) in [
            ("f(item0)", "item0", true),
            ("{ ...item0 }", "item0", true),
            ("value.n", "value", true),
            ("item01", "item0", false),
            ("values", "value", false),
            ("$value", "value", false),
            ("item0.value", "value", false),
            ("pushPath(path, \"value\")", "value", false),
            ("losslessInt64(path)", "value", false),
        ] {
            assert_eq!(super::reads(expression, name), read, "{expression}");
        }
    }

    /// The transform refusals one document sets off under `patch`.
    fn refusals(document: Value, patch: fn(&mut ResolvedConfig)) -> Vec<String> {
        let (_files, diagnostics, _) = compile_document(document, patch);
        diagnostics
            .into_iter()
            .filter(|diagnostic| matches!(diagnostic.code, "OASTS4301" | "OASTS4302"))
            .map(|diagnostic| diagnostic.message)
            .collect()
    }

    fn response_document(schema: Value) -> Value {
        json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/p": {
                    "get": {
                        "operationId": "probe",
                        "responses": {
                            "200": {
                                "description": "ok",
                                "content": { "application/json": { "schema": schema } }
                            }
                        }
                    }
                }
            },
            "components": {
                "schemas": {
                    "Tagged": {
                        "type": "object",
                        "required": ["kind"],
                        "properties": {
                            "kind": { "const": "tagged" },
                            "n": { "type": "integer", "format": "int64" }
                        }
                    },
                    "Open": {
                        "type": "object",
                        "properties": {
                            "kind": { "type": "string" },
                            "m": { "type": "integer", "format": "int64" }
                        }
                    }
                }
            }
        })
    }

    #[test]
    fn a_refusal_an_int64_alone_sets_off_names_the_int64_transform() {
        let int64 = json!({ "type": "integer", "format": "int64" });
        let documents = [
            // Two converting pattern properties that can match one key.
            response_document(json!({
                "type": "object",
                "patternProperties": { "^a": int64, "^ab": int64 }
            })),
            // A converting pattern property and one typing the shared keys otherwise.
            response_document(json!({
                "type": "object",
                "patternProperties": { "^a": int64, "^ab": { "type": "string" } }
            })),
            // A declared property under a converting index signature.
            response_document(json!({
                "type": "object",
                "properties": { "a": { "type": "string" } },
                "additionalProperties": int64
            })),
            // Index signatures disagreeing across the branches of an allOf.
            response_document(json!({
                "allOf": [
                    { "type": "object", "additionalProperties": int64 },
                    { "type": "object", "additionalProperties": { "type": "string" } }
                ]
            })),
            // A whole-value allOf branch leaving a converting property optional.
            response_document(json!({
                "allOf": [
                    {
                        "oneOf": [
                            { "$ref": "#/components/schemas/Tagged" },
                            {
                                "type": "object",
                                "required": ["kind"],
                                "properties": { "kind": { "const": "plain" } }
                            }
                        ],
                        "discriminator": { "propertyName": "kind" }
                    },
                    { "type": "object" }
                ]
            })),
            // Two numeric union branches.
            response_document(json!({ "oneOf": [int64, { "type": "number" }] })),
            // Two object branches differing only in which int64 property they require.
            response_document(json!({
                "oneOf": [
                    { "type": "object", "required": ["n"], "properties": { "n": int64 } },
                    { "type": "object", "properties": { "n": int64 } }
                ]
            })),
            // A defaultMapping branch whose tag no literal fixes.
            response_document(json!({
                "oneOf": [
                    { "$ref": "#/components/schemas/Tagged" },
                    { "$ref": "#/components/schemas/Open" }
                ],
                "discriminator": {
                    "propertyName": "kind",
                    "mapping": { "tagged": "#/components/schemas/Tagged" },
                    "defaultMapping": "#/components/schemas/Open"
                }
            })),
            // A content-type-discriminated request body mixing media ranges.
            json!({
                "openapi": "3.1.0",
                "info": { "title": "t", "version": "1" },
                "paths": {
                    "/p": {
                        "post": {
                            "operationId": "probe",
                            "requestBody": {
                                "required": true,
                                "content": {
                                    "application/json": {
                                        "schema": { "type": "object", "properties": { "id": int64 } }
                                    },
                                    "application/*": {
                                        "schema": { "type": "object", "properties": { "id": int64 } }
                                    }
                                }
                            },
                            "responses": { "204": { "description": "ok" } }
                        }
                    }
                }
            }),
        ];

        for document in documents {
            let messages = refusals(document.clone(), bigint_mode);
            assert_eq!(messages.len(), 1, "{document:#}\n{messages:#?}");
            let message = &messages[0];
            assert!(
                message.ends_with("set the integer representation back to number")
                    && !message.contains("date/time")
                    && !message.contains("back to string"),
                "{message}"
            );
        }
    }

    #[test]
    fn a_refusal_both_transforms_set_off_names_both_and_both_settings() {
        let at = json!({ "type": "string", "format": "date-time" });
        let int64 = json!({ "type": "integer", "format": "int64" });
        let union = response_document(json!({
            "oneOf": [
                { "type": "object", "properties": { "n": int64, "at": at } },
                { "type": "object", "properties": { "m": int64 } }
            ]
        }));
        assert_eq!(
            refusals(union, date_and_bigint_mode),
            [
                "branches 0 and 1 of this union convert date/time and int64 values differently, and no JSON value kind or discriminator tells them apart; declare a discriminator whose mapping resolves both branches and whose property each branch requires and fixes to a literal, or set the representation back to string and set the integer representation back to number"
            ]
        );
    }

    #[test]
    fn a_content_type_refusal_names_a_form_field_int64_only_where_its_media_is_json() {
        let at = json!({ "type": "string", "format": "date-time" });
        let int64 = json!({ "type": "integer", "format": "int64" });
        let document = |id_media: &str| {
            json!({
                "openapi": "3.1.0",
                "info": { "title": "t", "version": "1" },
                "paths": {
                    "/p": {
                        "post": {
                            "operationId": "probe",
                            "requestBody": {
                                "required": true,
                                "content": {
                                    "multipart/form-data": {
                                        "schema": {
                                            "type": "object",
                                            "properties": {
                                                "at": at,
                                                "id": int64
                                            }
                                        },
                                        "encoding": { "id": { "contentType": id_media } }
                                    },
                                    "text/*": { "schema": { "type": "string" } }
                                }
                            },
                            "responses": { "204": { "description": "ok" } }
                        }
                    }
                }
            })
        };
        assert_eq!(
            refusals(document("text/plain"), date_and_bigint_mode),
            [
                "a content-type-discriminated request body mixes media ranges with multiple arms, so its string contentType cannot select one date/time conversion; use concrete media types, or set the representation back to string"
            ]
        );
        assert_eq!(
            refusals(document("application/json"), date_and_bigint_mode),
            [
                "a content-type-discriminated request body mixes media ranges with multiple arms, so its string contentType cannot select one date/time and int64 conversion; use concrete media types, or set the representation back to string and set the integer representation back to number"
            ]
        );
    }
}

#[cfg(test)]
mod response_part_codec_tests {
    use serde_json::{Value, json};

    use super::tests::compile_document;
    use crate::config::{DateTimeRepresentation, IntegerRepresentation, ResolvedConfig};
    use crate::emit::GeneratedFile;

    fn bigint_mode(config: &mut ResolvedConfig) {
        config.types.integer = IntegerRepresentation::Bigint;
    }

    fn date_and_bigint_mode(config: &mut ResolvedConfig) {
        config.types.date_time = DateTimeRepresentation::Date;
        bigint_mode(config);
    }

    fn file<'files>(files: &'files [GeneratedFile], path: &str) -> &'files str {
        let found = files.iter().find(|file| file.relative_path == path);
        assert!(found.is_some(), "{path} is emitted");
        found.map_or("", |file| file.content.as_str())
    }

    fn refused(diagnostics: &[crate::diag::Diagnostic]) -> Vec<&str> {
        diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == "OASTS4302")
            .map(|diagnostic| diagnostic.message.as_str())
            .collect()
    }

    fn get(operation_id: &str, media: &str, content: Value) -> Value {
        json!({ "get": {
            "operationId": operation_id,
            "responses": { "200": { "description": "ok", "content": { media: content } } }
        } })
    }

    fn document(paths: Value) -> Value {
        json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "paths": paths
        })
    }

    /// `n` is an int64 and `x` a plain `type: number`, so a revive codec reads the exact token at `n` alone.
    fn counter() -> Value {
        json!({ "type": "object", "properties": {
            "n": { "type": "integer", "format": "int64" },
            "x": { "type": "number" }
        } })
    }

    /// Every buffered multipart position a JSON part decodes in: by name, repeated by name, under `additional`, by position in the prefix and the rest, and nested.
    fn parts_document() -> Value {
        document(json!({
            "/tally": get("readTally", "multipart/form-data", json!({
                "schema": { "type": "object", "properties": {
                    "doc": counter(),
                    "docs": { "type": "array", "items": counter() },
                    "label": { "type": "string" }
                } },
                "encoding": {
                    "doc": { "contentType": "application/json" },
                    "docs": { "contentType": "application/json" }
                }
            })),
            "/extra": get("readExtra", "multipart/form-data", json!({
                "schema": { "type": "object", "additionalProperties": counter() }
            })),
            "/pos": get("readPos", "multipart/mixed", json!({
                "schema": {
                    "type": "array",
                    "prefixItems": [
                        counter(),
                        { "type": "object", "properties": { "inner": counter(), "t": { "type": "string" } } }
                    ],
                    "items": counter()
                },
                "prefixEncoding": [
                    { "contentType": "application/json" },
                    { "contentType": "multipart/form-data", "encoding": { "inner": { "contentType": "application/json" } } }
                ],
                "itemEncoding": { "contentType": "application/json" }
            }))
        }))
    }

    #[test]
    fn every_buffered_json_part_reaching_an_int64_gets_a_hook_and_its_entry_the_reviver() {
        let (files, diagnostics, has_errors) = compile_document(parts_document(), bigint_mode);
        assert!(!has_errors, "{diagnostics:#?}");
        assert!(refused(&diagnostics).is_empty(), "{diagnostics:#?}");

        let tally = file(&files, "client/operations/readtally.ts");
        for expected in [
            "import { decodeReadTallyResponse200Part0, decodeReadTallyResponse200Part1, reviveReadTallyResponse200Part0, reviveReadTallyResponse200Part1 } from \"../transform/operations/readtally.js\";\n",
            "import { losslessInt64Reviver as $losslessInt64Reviver } from \"../transform/runtime.js\";\n",
            "export type ReadTallyResponse200Part0 = {\n  n?: bigint;\n  x?: number;\n};\n",
            "export type ReadTallyResponse200Part0Wire = {\n  n?: number | bigint | { readonly rawJSON: string };\n  x?: number;\n};\n",
            "export type ReadTallyResponse200Part1 = {\n  n?: bigint;\n  x?: number;\n};\n",
            "function checkReadTallyResponse200Part0(data: ReadTallyResponse200Part0Wire, lossless: unknown): unknown {\n  return decodeReadTallyResponse200Part0(reviveReadTallyResponse200Part0(data, lossless));\n}\n",
            "function checkReadTallyResponse200Part1(data: ReadTallyResponse200Part1Wire, lossless: unknown): unknown {\n  return decodeReadTallyResponse200Part1(reviveReadTallyResponse200Part1(data, lossless));\n}\n",
            "media: [[\"multipart/form-data\", { decode: decodeMultipartResponse, plan: { parts: [{ name: \"doc\", payload: \"json\", repeated: false, hook: checkReadTallyResponse200Part0 }, { name: \"docs\", payload: \"json\", repeated: true, hook: checkReadTallyResponse200Part1 }, { name: \"label\", payload: \"text\", repeated: false }], additional: { payload: \"wire\", repeated: false } }, lossless: $losslessInt64Reviver }]]",
        ] {
            assert!(tally.contains(expected), "{expected}\n{tally}");
        }
        let tally_codecs = file(&files, "client/transform/operations/readtally.ts");
        for expected in [
            "export function decodeReadTallyResponse200Part0(value: ReadTallyResponse200Part0Wire, path: ApplicationPath = []): ReadTallyResponse200Part0 {\n",
            // The repeated part's codec converts one occurrence, the array's item.
            "export function reviveReadTallyResponse200Part1(value: ReadTallyResponse200Part1Wire, lossless: unknown, path: ApplicationPath = []): ReadTallyResponse200Part1Wire {\n  return guarded(() => (withLosslessJson(lossless, () => ({\n    ...omit(value, \"n\"),\n    ...(value.n === undefined ? {} : { n: losslessInt64(pushPath(path, \"n\")) }),\n  }))), \"response\", P5);\n}\n",
        ] {
            assert!(
                tally_codecs.contains(expected),
                "{expected}\n{tally_codecs}"
            );
        }

        assert!(
            file(&files, "client/operations/readextra.ts").contains(
                "{ decode: decodeMultipartResponse, plan: { parts: [], additional: { payload: \"json\", repeated: false, hook: checkReadExtraResponse200Part0 } }, lossless: $losslessInt64Reviver }"
            )
        );
        let pos = file(&files, "client/operations/readpos.ts");
        assert!(
            pos.contains(
                "{ decodeParts: decodePositionalMultipartResponse, plan: { prefix: [{ naming: { kind: \"unnamed\" }, payload: \"json\", hook: checkReadPosResponse200Part0 }, { naming: { kind: \"unnamed\" }, payload: \"multipart\", nested: { parts: [{ name: \"inner\", payload: \"json\", repeated: false, hook: checkReadPosResponse200Part1 }, { name: \"t\", payload: \"text\", repeated: false }], additional: { payload: \"wire\", repeated: false } } }], rest: { naming: { kind: \"unnamed\" }, payload: \"json\", hook: checkReadPosResponse200Part2 }, required: 2 }, lossless: $losslessInt64Reviver }"
            ),
            "{pos}"
        );
        assert!(
            file(&files, "client/transform/operations/readpos.ts").contains(
                "export function reviveReadPosResponse200Part2(value: ReadPosResponse200Part2Wire, lossless: unknown, path: ApplicationPath = []): ReadPosResponse200Part2Wire {\n"
            )
        );
        // The payload type the types artifact declares does not move.
        assert!(
            file(&files, "types/operations/readtally.ts")
                .contains("export type ReadTallyResponse200 = unknown;\n")
        );
    }

    #[test]
    fn the_pre_conversion_result_carries_hooked_parts_as_the_caller_sees_them() {
        // A converting JSON error body makes the module declare the pre-conversion union `execute` returns, whose multipart arm the hook has already converted.
        let (files, diagnostics, has_errors) = compile_document(
            document(json!({
                "/a": { "get": {
                    "operationId": "readA",
                    "responses": {
                        "200": { "description": "ok", "content": { "multipart/form-data": {
                            "schema": { "type": "object", "properties": { "doc": counter() } },
                            "encoding": { "doc": { "contentType": "application/json" } }
                        } } },
                        "400": { "description": "bad", "content": { "application/json": { "schema": counter() } } }
                    }
                } }
            })),
            bigint_mode,
        );
        assert!(!has_errors, "{diagnostics:#?}");
        let client = file(&files, "client/operations/reada.ts");
        let wire = client
            .split_once("export type ReadAResultWire =")
            .map(|(_, wire)| wire);
        assert!(
            wire.is_some_and(|wire| wire.starts_with(
                "\n  | { outcome: 200; ok: true; status: 200; data: {\n    doc?: {\n      n?: bigint;\n      x?: number;\n    };\n"
            )),
            "{client}"
        );
    }

    #[test]
    fn a_component_named_like_a_part_codec_is_imported_under_an_alias() {
        // The module declares the pair `ReadAResponse200Part0` for the hooked part, so a component of that name the part references gives way.
        let mut document = document(json!({
            "/a": get("readA", "multipart/form-data", json!({
                "schema": { "type": "object", "properties": {
                    "doc": { "$ref": "#/components/schemas/ReadAResponse200Part0" }
                } },
                "encoding": { "doc": { "contentType": "application/json" } }
            }))
        }));
        document["components"] = json!({ "schemas": { "ReadAResponse200Part0": counter() } });
        let (files, diagnostics, has_errors) = compile_document(document, bigint_mode);
        assert!(!has_errors, "{diagnostics:#?}");
        let client = file(&files, "client/operations/reada.ts");
        assert!(
            client.contains("import type { ReadAResponse200Part0 as ReadAResponse200Part0Body, ReadAResponse200Part0Wire as ReadAResponse200Part0WireBody } from \"../../types/components/readaresponse200part0.js\";\n"),
            "{client}"
        );
    }

    #[test]
    fn a_selected_part_whose_media_include_no_text_revives_its_json_and_one_with_text_is_refused() {
        let int64 = json!({ "type": "integer", "format": "int64" });
        let selected = |schema: Value, content_type: &str| {
            document(json!({
                "/a": get("readA", "multipart/mixed", json!({
                    "schema": { "type": "array", "prefixItems": [schema], "items": false },
                    "prefixEncoding": [{ "contentType": content_type }]
                }))
            }))
        };
        // No media is text, so no text arrives to round an unsafe integer and the hook revives the JSON side; the union still fails on its own conversion, which is the only error.
        let (files, diagnostics, has_errors) = compile_document(
            selected(
                json!({ "anyOf": [int64, {}] }),
                "application/json, image/png",
            ),
            bigint_mode,
        );
        assert!(has_errors, "{diagnostics:#?}");
        assert!(refused(&diagnostics).is_empty(), "{diagnostics:#?}");
        assert_eq!(diagnostics.len(), 1, "{diagnostics:#?}");
        assert!(
            diagnostics[0]
                .message
                .starts_with("branches 0 and 1 of this union convert int64 values differently"),
            "{diagnostics:#?}"
        );
        let client = file(&files, "client/operations/reada.ts");
        assert!(
            client.contains("payload: \"selected\", admitted: [\"application/json\", \"image/png\"], payloads: [\"json\", \"binary\"], hook: checkReadAResponse200Part0 }"),
            "{client}"
        );
        // A text media the part may arrive under reads an open string beside the int64 as that string, which keeps no int64 exact.
        let (_files, diagnostics, has_errors) = compile_document(
            selected(
                json!({ "anyOf": [int64, { "type": "string" }] }),
                "application/json, text/plain",
            ),
            bigint_mode,
        );
        assert!(has_errors, "{diagnostics:#?}");
        assert_eq!(
            refused(&diagnostics),
            [
                "response '200' entry 'multipart/mixed' applies an int64 transform, but its payload is the array its parts decode to rather than the shape its schema renders, and no emitted codec converts that array; set the integer representation back to number"
            ],
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn no_hook_or_reviver_is_rendered_where_no_part_converts_an_int64() {
        let (files, diagnostics, has_errors) =
            compile_document(parts_document(), |_config: &mut ResolvedConfig| {});
        assert!(!has_errors, "{diagnostics:#?}");
        for base in ["readtally", "readextra", "readpos"] {
            let client = file(&files, &format!("client/operations/{base}.ts"));
            assert!(!client.contains("hook:"), "{client}");
            assert!(!client.contains("losslessInt64Reviver"), "{client}");
        }
    }

    #[test]
    fn a_buffered_part_refusal_names_an_int64_only_where_no_hook_could_decode_it() {
        let int64 = json!({ "type": "integer", "format": "int64" });
        // A text media reads a part admitting a free string as that string, so its digits never reach the hook.
        let (_files, diagnostics, has_errors) = compile_document(
            document(json!({
                "/tally": get("readTally", "multipart/form-data", json!({
                    "schema": { "type": "object", "properties": {
                        "free": { "anyOf": [int64, { "type": "string" }] }
                    } },
                    "encoding": { "free": { "contentType": "application/json, text/plain" } }
                }))
            })),
            bigint_mode,
        );
        assert!(has_errors, "{diagnostics:#?}");
        assert_eq!(
            refused(&diagnostics),
            [
                "response '200' entry 'multipart/form-data' applies an int64 transform, but its payload is the object its parts decode to rather than the shape its schema renders, and no emitted codec converts that object; set the integer representation back to number"
            ],
        );

        // A JSON part reaching a date/time keeps no hook and is refused for the date/time alone, since its int64 would convert without it, and a nested part is refused through the part of its own body.
        let (_files, diagnostics, has_errors) = compile_document(
            document(json!({
                "/pos": get("readPos", "multipart/mixed", json!({
                    "schema": { "type": "array", "prefixItems": [{ "type": "object", "properties": {
                        "inner": { "type": "object", "properties": {
                            "n": int64,
                            "at": { "type": "string", "format": "date-time" }
                        } }
                    } }] },
                    "prefixEncoding": [{ "contentType": "multipart/form-data", "encoding": { "inner": { "contentType": "application/json" } } }]
                }))
            })),
            date_and_bigint_mode,
        );
        assert!(has_errors, "{diagnostics:#?}");
        assert_eq!(
            refused(&diagnostics),
            [
                "response '200' entry 'multipart/mixed' applies a date/time transform, but its payload is the array its parts decode to rather than the shape its schema renders, and no emitted codec converts that array; set the representation back to string"
            ],
        );

        // A part whose text media reads its digits as a free string loses its int64 whatever happens to the date/time beside it, so the refusal names both.
        let (_files, diagnostics, has_errors) = compile_document(
            document(json!({
                "/tally": get("readTally", "multipart/form-data", json!({
                    "schema": { "type": "object", "properties": {
                        "free": { "anyOf": [int64, { "type": "string" }, { "type": "object", "properties": {
                            "at": { "type": "string", "format": "date-time" }
                        } }] }
                    } },
                    "encoding": { "free": { "contentType": "application/json, text/plain" } }
                }))
            })),
            date_and_bigint_mode,
        );
        assert!(has_errors, "{diagnostics:#?}");
        assert_eq!(
            refused(&diagnostics),
            [
                "response '200' entry 'multipart/form-data' applies a date/time transform and an int64 transform, but its payload is the object its parts decode to rather than the shape its schema renders, and no emitted codec converts that object; set the representation back to string and set the integer representation back to number"
            ],
        );
    }

    #[test]
    fn a_part_admitting_an_object_beside_an_int64_reads_its_text_as_the_int64_its_digits_spell() {
        let (files, diagnostics, has_errors) = compile_document(
            document(json!({
                "/tally": get("readTally", "multipart/form-data", json!({
                    "schema": { "type": "object", "properties": {
                        "either": { "anyOf": [
                            { "type": "integer", "format": "int64" },
                            { "type": "object", "properties": { "s": { "type": "string" } } }
                        ] }
                    } },
                    "encoding": { "either": { "contentType": "application/json, text/plain" } }
                }))
            })),
            bigint_mode,
        );
        assert!(!has_errors, "{diagnostics:#?}");
        assert!(refused(&diagnostics).is_empty(), "{diagnostics:#?}");
        let client = file(&files, "client/operations/readtally.ts");
        assert!(
            client.contains(
                "{ name: \"either\", payload: \"selected\", admitted: [\"application/json\", \"text/plain\"], payloads: [\"json\", \"text\"], scalar: \"int64\", repeated: false, hook: checkReadTallyResponse200Part0 }"
            ),
            "{client}"
        );
    }

    #[test]
    fn a_positional_int64_part_mixing_json_and_text_names_the_int64_its_digits_spell() {
        let int64 = json!({ "type": "integer", "format": "int64" });
        let selected = json!({ "contentType": "application/json, text/plain" });
        let (files, diagnostics, has_errors) = compile_document(
            document(json!({
                "/pos": get("readPos", "multipart/mixed", json!({
                    "schema": { "type": "array", "prefixItems": [
                        int64,
                        { "anyOf": [int64, { "enum": ["auto"] }] },
                        { "type": "number" }
                    ] },
                    "prefixEncoding": [selected, selected, selected]
                }))
            })),
            bigint_mode,
        );
        assert!(!has_errors, "{diagnostics:#?}");
        let client = file(&files, "client/operations/readpos.ts");
        for expected in [
            " An int64 or boolean part whose media mix JSON and text decodes under the declared media its Content-Type matches, a JSON media as JSON and any other as the int64 its digits spell or the boolean its text spells, and one matching none of them fails the decode.",
            " A part admitting an int64 or boolean and a closed set of strings whose media mix JSON and text decodes under the declared media its Content-Type matches, a JSON media as JSON and any other as the int64 its digits spell or the boolean its text spells or else as its text, except the text null, which fails the decode unless it is one of the part's strings, and one matching none of them fails the decode.",
            // A part whose number is a JavaScript number keeps its note as it was.
            " A number or boolean part whose media mix JSON and text decodes under the declared media its Content-Type matches, a JSON media as JSON and any other as the number or boolean its text spells, and one matching none of them fails the decode.",
        ] {
            assert!(client.contains(expected), "{expected}\n{client}");
        }
        assert!(
            !client.contains("A part admitting a number or boolean and a closed set of strings"),
            "{client}"
        );
    }
}
