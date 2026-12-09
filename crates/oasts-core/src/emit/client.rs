//! Fetch client artifact emission from the client planning IR.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use crate::client_model::{
    AuthAlternative, AuthKind, AuthSchemeUse, BaseUrlPlan, BodyPlan, ByValueMedia, ClientModel,
    DecoderClass, FieldFraming, FieldSerializationPlan, FormFieldPlan, HelperId,
    MAX_FOLDED_REST_ELEMENTS, MemberChecks, MultipartResponsePayload, MultipartResponsePlan,
    MultipartResponseShape, NamedMultipartResponsePlan, NestedPartsPlan, OperationPlan,
    ParameterPlan, PartDecodedType, PartHeaderPlan, PartMediaPlan, PartNaming, PartPosition,
    PartValueType, PayloadDisposition, PayloadKind, PositionalPartPlan, PositionalPartsPlan,
    PositionalResponsePart, PositionalResponsePlan, QuerystringEncoding, QuerystringPlan,
    ResponseMatchKind, ResponseMediaPlan, ResponsePlan, ScalarPartKind, StreamItems, TextArmValue,
    binary_only_media,
};
use crate::config::{
    AuthEnforcement, CacheMode, CredentialsMode, DocumentationConfig, FetchDefaults, RedirectMode,
    ReferrerPolicyValue, RequestModeValue, ValidationEngine,
};
use crate::ir::{
    NamedSecurityScheme, Operation, Param, ParamLocation, ParamStyle, PrimitiveType,
    QuerystringParam, SchemaNode, SecKind, SegmentPart, ServerVariable, SourceRef,
};
use crate::media::{MediaRangeKind, media_essence};
use crate::response_media::{SequenceKind, StreamKind};
use crate::transform::TransformKind;
use foldhash::{HashMap, HashMapExt, HashSet, HashSetExt};

use super::model::{EmissionModel, Registrar, TextEventInt64};
use super::paths::{TRANSFORM_SUBDIR, relative_import};
use super::runtime_assets::{RuntimeSelection, emit_runtime_files};
use super::validators::{
    has_wrapped_field, operation_parameter_validator_names, querystring_validator_position,
};
use super::{
    ClientDocKind, Emitter as TypesEmitter, GeneratedFile, NULL_EXCLUDING_GENERIC,
    OBJECT_EXCLUDING_GENERIC, ParameterGroup, PartRead, PartReadNaming, RequestBodyAccess,
    StreamedUnits, TypeAxis, TypePosition, assign_import_aliases, encode_comment_text,
    import_clause, import_extension, push_indent, render_property_key, render_ts_string,
    renders_top_level_union, request_body_validator_positions, response_media_names,
    sse_envelope_name, uppercase_first, write_client_operation_tsdoc, write_source_metadata,
};

pub(crate) fn emit_client_from_model(
    model: &EmissionModel<'_>,
    registrar: &mut Registrar<'_>,
    client: &ClientModel,
) -> Vec<GeneratedFile> {
    let mut files = Vec::new();
    let mut helper_ids = BTreeSet::new();
    let mut aggregate_entries = Vec::new();

    for plan in &client.operations {
        let Some(allocated) = model
            .analyzed
            .operation_names
            .iter()
            .find(|allocated| allocated.operation_index == plan.operation_index)
            .cloned()
        else {
            continue;
        };
        let Some(file_base) = model.operation_files[plan.operation_index].clone() else {
            continue;
        };
        let operation = model.analyzed.ir.operations[plan.operation_index].clone();
        helper_ids.extend(
            plan.param_plans
                .iter()
                .map(|parameter| parameter.resolved.helper.region_id().to_owned()),
        );
        // The response decoder is a helper region like any serializer, so a document that declares
        // no multipart response never carries it — and the operation modules that do declare one are
        // the only ones importing it, which is what keeps it out of an unrelated operation's bundle.
        if plan.response_table.iter().any(response_decodes_multipart) {
            helper_ids.insert(MULTIPART_RESPONSE_REGION.to_owned());
        }
        if plan_decodes_sse(plan) {
            helper_ids.insert(SSE_DECODE_REGION.to_owned());
            helper_ids.insert(RAW_STREAM_REGION.to_owned());
        }
        if plan_decodes_sequence(plan) {
            helper_ids.insert(SEQUENCE_DECODE_REGION.to_owned());
            helper_ids.insert(RAW_STREAM_REGION.to_owned());
        }
        // The part decoder reads each part with the buffered multipart decoder's functions, which `response_decodes_multipart` already selects, and counts parts with `stream-raw`'s.
        if plan_decodes_multipart_stream(plan) {
            helper_ids.insert(MULTIPART_STREAM_REGION.to_owned());
            helper_ids.insert(RAW_STREAM_REGION.to_owned());
        }
        if plan_reads_raw_stream(plan) {
            helper_ids.insert(RAW_STREAM_REGION.to_owned());
        }
        if let Some(body) = &plan.body_plan {
            if body_sends_event_stream(body) {
                helper_ids.insert(SSE_ENCODE_REGION.to_owned());
            }
            for_each_stream_kind(body, &mut |kind| {
                helper_ids.insert(sequence_encoder(kind).0.to_owned());
            });
        }
        let relative_path = format!("{}/operations/{file_base}.ts", model.dirs.client);
        registrar.register_path(&relative_path, &operation.source);
        let content = emit_operation(
            model,
            registrar,
            &operation,
            plan,
            &allocated.name,
            &file_base,
            &relative_path,
        );
        files.push(GeneratedFile {
            relative_path,
            content,
        });
        aggregate_entries.push((allocated.name, file_base));
    }

    let source = client
        .operations
        .first()
        .map(|plan| {
            model.analyzed.ir.operations[plan.operation_index]
                .source
                .clone()
        })
        .unwrap_or_default();
    if model
        .config
        .client
        .as_ref()
        .is_some_and(|client| client.aggregate)
    {
        let namespace = model.config.namespace.clone();
        let relative_path = format!("{}/{namespace}.ts", model.dirs.client);
        registrar.register_path(&relative_path, &source);
        files.push(GeneratedFile {
            relative_path,
            content: emit_aggregate(model, &namespace, &aggregate_entries),
        });
    }
    if let Some(auth_file) = emit_document_auth(model, client) {
        registrar.register_path(&auth_file.relative_path, &source);
        files.push(auth_file);
    }
    // This emitter receives a client model only after resolved config enabled the client artifact.
    let base_url = model
        .config
        .client
        .as_ref()
        .expect("client emission requires resolved client config")
        .base_url
        .clone();
    // Every server the client model exposes, across all operations (an operation-level `servers`
    // override plans its own list rather than inheriting the root): the `serverVariables` transport
    // config type must admit whatever any of them could require at the selected index.
    let mut server_variables: Vec<(String, ServerVariable)> = Vec::new();
    // Operations that resolve to the same server list (the common case: every operation inheriting
    // the root servers) re-present identical server entries; collecting each distinct URL once folds
    // those exact repeats out while leaving the first-seen variable union unchanged.
    let mut seen_servers: HashSet<&str> = HashSet::new();
    for plan in &client.operations {
        if let BaseUrlPlan::Server { servers, .. } = &plan.base_url {
            for server in servers {
                if seen_servers.insert(server.url.as_str()) {
                    server_variables.extend(server.variables.iter().cloned());
                }
            }
        }
    }
    files.extend(emit_runtime_files(RuntimeSelection {
        model,
        registrar,
        helper_ids: &helper_ids,
        base_url: &base_url,
        relative_server_url: client.base_url_required,
        source: &source,
        server_variables: &server_variables,
    }));
    files.sort_unstable_by(|left, right| left.relative_path.cmp(&right.relative_path));
    files
}

fn emit_aggregate(
    model: &EmissionModel<'_>,
    namespace: &str,
    entries: &[(String, String)],
) -> String {
    let extension = import_extension(model);
    let mut output = model.header();
    for (name, file_base) in entries {
        output.push_str("import { ");
        output.push_str(name);
        output.push_str(", ");
        output.push_str(name);
        output.push_str("OrThrow } from ");
        output.push_str(&render_ts_string(&format!(
            "./operations/{file_base}{extension}"
        )));
        output.push_str(";\n");
    }
    if !entries.is_empty() {
        output.push('\n');
    }
    output.push_str("export const ");
    output.push_str(namespace);
    output.push_str(" = { ");
    output.push_str(
        &entries
            .iter()
            .flat_map(|(name, _)| [name.clone(), format!("{name}OrThrow")])
            .collect::<Vec<_>>()
            .join(", "),
    );
    output.push_str(" } as const;\n");
    output
}

/// The generated per-document `client/auth.ts`: a `DocumentAuthProviders` interface with one
/// property per client-usable security scheme, in the document's scheme-declaration order. An
/// oauth2 scheme's declared scopes and scopes required by operations become a string-literal union
/// so a provider implementation typed against the property narrows `AuthContext.scopes` (empty
/// combined set → plain `AuthProvider`); every other kind stays a plain `AuthProvider`, and an http
/// scheme's `bearerFormat` is surfaced as a per-property `@remarks` — which is why this is a
/// per-property interface, not a mapped type.
///
/// Type-only surface, no runtime constructor, by two independent reasons: the module is only
/// typechecked (the conformance/e2e harness loads `runtime/transport.ts` and `client/api.ts`, never
/// this file), and a scope-narrowed `AuthProvider<Scope>` is not assignable to the plain
/// `AuthProvider` slot the shared `createTransport` exposes — so a generated delegator forwarding a
/// scope-narrowed provider map to `createTransport` cannot typecheck without an escape hatch.
/// Consumers apply this interface when authoring providers instead.
///
/// Returns `None` when the document has no client-usable scheme (nothing to type), so no empty
/// module is emitted. Client-usability reuses `build_client_model`'s planning: a scheme is usable
/// exactly when it survives into some operation's `auth_plan`, which already drops every scheme the
/// fetch client cannot serialize.
fn emit_document_auth(model: &EmissionModel<'_>, client: &ClientModel) -> Option<GeneratedFile> {
    let mut usable: HashSet<&str> = HashSet::new();
    for plan in &client.operations {
        for alternative in &plan.auth_plan {
            for scheme in alternative {
                usable.insert(scheme.name.as_str());
            }
        }
    }
    if usable.is_empty() {
        return None;
    }

    let mut body = String::new();
    for scheme in &model.analyzed.ir.security_schemes {
        if !usable.contains(scheme.name.as_str()) {
            continue;
        }
        push_auth_provider_doc(&mut body, scheme);
        body.push_str("  ");
        body.push_str(&render_property_key(&scheme.name));
        body.push_str(": ");
        body.push_str(&document_auth_provider_type(
            &scheme.name,
            &scheme.kind,
            client,
        ));
        body.push_str(";\n");
    }

    let extension = import_extension(model);
    let relative_path = format!("{}/auth.ts", model.dirs.client);
    let mut output = model.header();
    output.push_str("import type { AuthProvider } from ");
    output.push_str(&render_ts_string(&relative_import(
        &relative_path,
        &[model.dirs.runtime, "transport"],
        &extension,
    )));
    output.push_str(";\n\nexport interface DocumentAuthProviders {\n");
    output.push_str(&body);
    output.push_str("}\n");
    Some(GeneratedFile {
        relative_path,
        content: output,
    })
}

/// The TSDoc block on one auth provider property: the bearer token format or the OAuth 2.0 authorization server metadata URL as remarks, then `@deprecated` for a scheme the document deprecates. A scheme with none of them gets no block.
///
/// The value is encoded on its own, so a fence it opens on its first line is still read as one, and each of its lines is written as a comment line.
fn push_auth_provider_doc(body: &mut String, scheme: &NamedSecurityScheme) {
    let remark = match &scheme.kind {
        SecKind::Http {
            bearer_format: Some(format),
            ..
        } => Some(format!(
            "Bearer token format: {}",
            encode_comment_text(format)
        )),
        SecKind::OAuth2 {
            metadata_url: Some(url),
            ..
        } => Some(format!(
            "Authorization server metadata: {}",
            encode_comment_text(url)
        )),
        _ => None,
    };
    if remark.is_none() && !scheme.deprecated {
        return;
    }
    body.push_str("  /**\n");
    if let Some(remark) = &remark {
        body.push_str("   * @remarks\n");
        for line in remark.split('\n') {
            body.push_str("   * ");
            body.push_str(line);
            body.push('\n');
        }
    }
    if scheme.deprecated {
        if remark.is_some() {
            body.push_str("   * \n");
        }
        body.push_str("   * @deprecated This security scheme is deprecated.\n");
    }
    body.push_str("   */\n");
}

/// The `AuthProvider` type for one scheme property. Oauth2 carries its declared and required scopes
/// as a first-seen string-literal union; every other kind (including openIdConnect, whose scopes
/// are IdP-defined and invisible to the document) is a plain `AuthProvider`.
fn document_auth_provider_type(name: &str, kind: &SecKind, client: &ClientModel) -> String {
    match kind {
        SecKind::OAuth2 { flows, .. } => {
            let mut scopes = flows.declared_scopes();
            for plan in &client.operations {
                for alternative in &plan.auth_plan {
                    for scheme in alternative {
                        if scheme.name == name {
                            for scope in &scheme.scopes {
                                if !scopes.contains(&scope.as_str()) {
                                    scopes.push(scope);
                                }
                            }
                        }
                    }
                }
            }
            if scopes.is_empty() {
                "AuthProvider".to_owned()
            } else {
                let union = scopes
                    .iter()
                    .map(|scope| render_ts_string(scope))
                    .collect::<Vec<_>>()
                    .join(" | ");
                format!("AuthProvider<{union}>")
            }
        }
        _ => "AuthProvider".to_owned(),
    }
}

fn emit_operation(
    model: &EmissionModel<'_>,
    registrar: &mut Registrar<'_>,
    operation: &Operation,
    plan: &OperationPlan,
    allocated_name: &str,
    file_base: &str,
    // Where this module will be written. Every import it emits is relative to it.
    self_path: &str,
) -> String {
    let stem = uppercase_first(allocated_name);
    let transforming = model.transform_facts().enabled();
    let conversions = response_conversions(model, plan, &stem);
    let response_transforms = response_transform_bindings(model, plan, &stem, &conversions);
    let request_transforms = request_transform_binding(model, plan);
    let slot_codecs = request_slot_codecs(model, plan, &stem);
    let part_codecs = response_part_codecs(model, plan, &stem);
    // The object the request actually dispatches, named once: the validators read it and `execute`
    // receives it, and two spellings of the same choice would disagree as an undeclared binding in
    // the emitted module rather than as a failure here.
    let dispatch_root = if request_transforms { "wire" } else { "input" };
    let mut operation_type_names = operation_type_imports(plan, &stem, &conversions);
    let uses_typed_headers = plan
        .response_table
        .iter()
        .any(|response| response.has_headers);
    // The client names `SseEvent` from the runtime rather than the types artifact: it already
    // imports the rest of the result vocabulary from there, and the runtime is emitted for every
    // client, while the types artifact's own copy exists for the case where no client is.
    // Only the branches this module renders inline actually write the word: an alias-path branch
    // names its payload through the types artifact, which imports its own copy. Importing it
    // regardless would leave an unused binding in most streaming modules, which is a hard failure
    // under a consumer's `noUnusedLocals`.
    // An OpenAPI 3.2 event-stream request body renders its events inline in the input, so it writes the word too.
    let uses_sse_event = plan.response_table.iter().any(|response| {
        matches!(response.payload, PayloadDisposition::Payload)
            && renders_payload_inline(response)
            && response.media.iter().any(|entry| {
                entry
                    .decoder
                    .stream()
                    .is_some_and(|kind| kind.names_sse_event(false))
            })
    }) || plan.body_plan.as_ref().is_some_and(|body| {
        let mut names = false;
        for_each_stream_kind(body, &mut |kind| {
            names |= StreamKind::Sequence(kind).names_sse_event(true);
        });
        names
    });
    let mut component_imports = BTreeMap::<String, BTreeSet<String>>::new();
    let documentation = model.config.documentation.clone();
    // Everything that renders a component type lives in this one borrow scope, because the scope
    // has to end before `model.header()` can reborrow the model mutably.
    let (
        input,
        input_wire,
        request_twin,
        entry_pairs,
        result_type,
        envelope_type,
        component_aliases,
        alias_diagnostics,
    ) = {
        let renderer = TypesEmitter::new(model);
        for parameter in &plan.param_plans {
            renderer.collect_operation_imports(
                &parameter.schema,
                TypePosition::Request,
                TypeAxis::Application,
                &mut component_imports,
            );
            if request_transforms && parameter_transforms(model, parameter) {
                renderer.collect_operation_imports(
                    &parameter.schema,
                    TypePosition::Request,
                    TypeAxis::Wire,
                    &mut component_imports,
                );
            }
        }
        if let Some(querystring) = &plan.querystring_plan {
            collect_querystring_imports(
                &renderer,
                querystring,
                TypeAxis::Application,
                &mut component_imports,
            );
            if request_transforms && querystring_transforms(model, querystring) {
                collect_querystring_imports(
                    &renderer,
                    querystring,
                    TypeAxis::Wire,
                    &mut component_imports,
                );
            }
        }
        if let Some(body) = &plan.body_plan {
            collect_body_imports(
                &renderer,
                body,
                TypeAxis::Application,
                &mut component_imports,
            );
            if request_transforms {
                collect_body_imports(&renderer, body, TypeAxis::Wire, &mut component_imports);
            }
        }
        // Each part and item codec's pair names the components its value reaches on both axes.
        for (schema, position) in slot_codecs
            .iter()
            .map(|codec| (&codec.schema, TypePosition::Request))
            .chain(
                part_codecs
                    .iter()
                    .map(|codec| (&codec.schema, TypePosition::Response)),
            )
        {
            for axis in [TypeAxis::Application, TypeAxis::Wire] {
                renderer.collect_operation_imports(schema, position, axis, &mut component_imports);
            }
        }
        // A content-type-discriminated branch renders each media entry's own schema inline instead
        // of the status-wide alias, so those entries' component references import from here.
        for (index, response) in plan.response_table.iter().enumerate() {
            if renders_payload_inline(response)
                && matches!(response.payload, PayloadDisposition::Payload)
            {
                for (entry_index, entry) in response.media.iter().enumerate() {
                    collect_response_entry_imports(
                        &renderer,
                        entry,
                        TypeAxis::Application,
                        &mut component_imports,
                    );
                    // A converting entry's wire twin names the wire form of every component its
                    // payload reaches, the same rule the request twin follows.
                    if entry_payload_alias(conversions.get(index), entry_index).is_some() {
                        collect_response_entry_imports(
                            &renderer,
                            entry,
                            TypeAxis::Wire,
                            &mut component_imports,
                        );
                    }
                }
            }
            // An event pair is declared here whether or not the branch renders its arms inline —
            // a stream is one payload on both surfaces, so a branch can name its status-wide alias
            // and still declare the event pair its codec converts between.
            for (entry_index, entry) in response.media.iter().enumerate() {
                if event_pair_alias(conversions.get(index), entry_index).is_some() {
                    for axis in [TypeAxis::Application, TypeAxis::Wire] {
                        renderer.collect_operation_imports(
                            &entry.schema,
                            TypePosition::Response,
                            axis,
                            &mut component_imports,
                        );
                    }
                }
            }
        }
        // No component import means nothing can be shadowed, so the declaration set is not built.
        let (aliases, diagnostics) = if component_imports.is_empty() {
            (HashMap::new(), Vec::new())
        } else {
            // The interned set is extended only when a representation renders a global, so the
            // `string` default still borrows it and owns nothing per module.
            let mut globals = super::representation_globals(&model.config.types);
            globals.extend(super::querystring_globals(model, operation));
            if plan.body_plan.as_ref().is_some_and(body_excludes_null)
                || responses_exclude_null(&plan.response_table)
            {
                globals.insert(NULL_EXCLUDING_GENERIC);
            }
            if plan.body_plan.as_ref().is_some_and(body_excludes_objects) {
                globals.insert(OBJECT_EXCLUDING_GENERIC);
            }
            if plan.body_plan.as_ref().is_some_and(body_takes_upload) {
                globals.extend(CLIENT_UPLOAD_GLOBALS);
            }
            if plan.body_plan.as_ref().is_some_and(body_takes_bytes)
                || responses_decode_bytes(&plan.response_table)
            {
                globals.insert("Uint8Array");
            }
            let extended;
            // A module writing `SseEvent` imports it from the runtime, so a component of that name is aliased away from it.
            // A response stream is named here only on a branch that renders its payload inline; the others name the types artifact's status-wide alias.
            globals.extend(super::request_stream_globals(operation));
            for response in plan.response_table.iter().filter(|response| {
                matches!(response.payload, PayloadDisposition::Payload)
                    && renders_payload_inline(response)
            }) {
                for kind in response
                    .media
                    .iter()
                    .filter_map(|entry| entry.decoder.stream())
                {
                    globals.extend(super::stream_payload_globals(kind, false));
                }
            }
            let reserved = if globals.is_empty() && !uses_sse_event {
                client_module_bindings()
            } else {
                extended = client_module_bindings()
                    .iter()
                    .copied()
                    .chain(globals)
                    .chain(uses_sse_event.then_some("SseEvent"))
                    .collect::<BTreeSet<&str>>();
                &extended
            };
            assign_import_aliases(
                &client_declarations(
                    &stem,
                    &operation_type_names,
                    transforming,
                    &conversions,
                    &slot_codecs,
                    &part_codecs,
                ),
                reserved,
                &component_imports,
                &operation.source,
            )
        };
        renderer.set_import_aliases(aliases.clone());
        let arms = response_result_arms(&renderer, plan, &stem, &conversions, false);
        // Each converting media entry's payload pair, declared above the unions that name it, after the pair of each part and item codec the request body runs.
        let mut entry_pairs = render_slot_codec_pairs(&renderer, &slot_codecs);
        entry_pairs.push_str(&render_entry_payload_pairs(&renderer, plan, &conversions));
        entry_pairs.push_str(&render_part_codec_pairs(&renderer, &part_codecs));
        let mut result_type = render_result_type(&arms, plan, &stem, "");
        // The pre-conversion union is declared next to the converted one so a reader sees both
        // surfaces in the module that converts between them, and so `execute`'s type argument names
        // a declaration rather than an inline union.
        if !response_transforms.is_empty() {
            let wire_arms = response_result_arms(&renderer, plan, &stem, &conversions, true);
            result_type.push('\n');
            result_type.push_str(&render_result_type(&wire_arms, plan, &stem, "Wire"));
        }
        // Whether the types artifact declared the request's wire twin. `render_input` names it on
        // the wire axis, so the same answer decides both the rendering and the import below.
        let request_twin = renderer.request_transforms(operation);
        let input_wire = request_transforms.then(|| {
            render_input(
                &renderer,
                operation,
                plan,
                &stem,
                &documentation,
                TypeAxis::Wire,
                request_twin,
            )
        });
        (
            render_input(
                &renderer,
                operation,
                plan,
                &stem,
                &documentation,
                TypeAxis::Application,
                request_twin,
            ),
            input_wire,
            request_twin,
            entry_pairs,
            result_type,
            successful_envelope_union(&arms),
            aliases,
            diagnostics,
        )
    };
    for diagnostic in alias_diagnostics {
        registrar.sink.push(diagnostic);
    }
    // The wire input names the request's wire twin for its JSON body member, so that declaration
    // has to come across with the rest of the operation's types.
    if input_wire.is_some()
        && request_twin
        && plan.body_plan.as_ref().is_some_and(body_uses_json_alias)
    {
        operation_type_names.insert(format!("{stem}RequestWire"));
    }
    let mut function_docs_operation = operation.clone();
    for parameter in &mut function_docs_operation.parameters {
        parameter.description = None;
    }

    let extension = import_extension(model);
    // Operation client emission is reachable only from the enabled client artifact pipeline.
    let auth_enforcement = model
        .config
        .client
        .as_ref()
        .expect("client emission requires client config")
        .auth_enforcement;
    let (imports_basic_credential, imports_cookie_credential, imports_client_certificate) =
        call_args_credentials(plan, auth_enforcement);
    let unchecked_response = model
        .config
        .validation
        .as_ref()
        .is_some_and(|validation| !validation.response);
    let streamed = StreamedUnits::of(
        plan.response_table
            .iter()
            .filter(|response| {
                matches!(response.payload, PayloadDisposition::Payload)
                    && !matches!(
                        response_body_side(response.kind, &response.match_key),
                        ResponseBody::Error
                    )
            })
            .flat_map(|response| &response.media)
            .filter_map(|entry| entry.decoder.stream()),
    );
    let decoding_notes = multipart_decoding_notes(plan);
    let (validate_request, validate_response) = validation_flags(model);
    let request_checks = request_validation_checks(
        model,
        operation,
        plan,
        &stem,
        validate_request,
        dispatch_root,
    );
    let response_checks = response_validation_checks(plan, &stem, validate_response);
    let event_checks = event_pipelines(model, plan, &stem, validate_response, &conversions);
    // Only the checks that name a validator: a per-event pipeline that converts without validating
    // names no validator module, and changes nothing about the functions this module declares —
    // its codec runs inside the runtime, so `orThrow` still delegates straight to the kernel.
    let validation_binding = !request_checks.is_empty()
        || !response_checks.is_empty()
        || event_checks.iter().any(|check| check.validator.is_some());
    let mut output = model.header();
    write_component_imports(
        &mut output,
        component_imports,
        &component_aliases,
        &extension,
        self_path,
        model.dirs.types,
    );
    if !operation_type_names.is_empty() {
        output.push_str("import type { ");
        output.push_str(
            &operation_type_names
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join(", "),
        );
        output.push_str(" } from ");
        output.push_str(&render_ts_string(&relative_import(
            self_path,
            &[model.dirs.types, "operations", file_base],
            &extension,
        )));
        output.push_str(";\n");
    }
    if uses_typed_headers {
        output.push_str("import type { TypedHeaders } from ");
        output.push_str(&render_ts_string(&relative_import(
            self_path,
            &[model.dirs.types, "headers"],
            &extension,
        )));
        output.push_str(";\n");
    }
    output.push_str(if uses_sse_event {
        "import type { RequestPhaseFailure, ResponseMeta, ResponsePhaseFailure, SseEvent, UnknownHttpError } from "
    } else {
        "import type { RequestPhaseFailure, ResponseMeta, ResponsePhaseFailure, UnknownHttpError } from "
    });
    output.push_str(&render_ts_string(&relative_import(
        self_path,
        &[model.dirs.runtime, "result"],
        &extension,
    )));
    output.push_str(";\n");
    // `unwrap` reuses the result module's failed-branch throw so the orThrow variant delegates to
    // the bound base function instead of the runtime's unbound executeOrThrow. `TransformError` is
    // the class a conversion's catch narrows on, and comes from the same module.
    let binds_transform = request_transforms || !response_transforms.is_empty();
    let result_values = match (binds_transform, validation_binding || binds_transform) {
        (true, _) => "TransformError, unwrap",
        (false, true) => "unwrap",
        (false, false) => "",
    };
    if !result_values.is_empty() {
        output.push_str("import { ");
        output.push_str(result_values);
        output.push_str(" } from ");
        output.push_str(&render_ts_string(&relative_import(
            self_path,
            &[model.dirs.runtime, "result"],
            &extension,
        )));
        output.push_str(";\n");
    }
    let mut helper_names = plan
        .param_plans
        .iter()
        .map(|parameter| helper_export_name(parameter.resolved.helper))
        .collect::<BTreeSet<_>>();
    for response in plan
        .response_table
        .iter()
        .filter(|response| response_decodes_multipart(response))
    {
        for media in &response.media {
            match &media.multipart {
                Some(MultipartResponsePlan::Named(_)) => {
                    helper_names.insert(MULTIPART_RESPONSE_DECODER);
                }
                Some(MultipartResponsePlan::Positional(_)) => {
                    helper_names.insert(POSITIONAL_RESPONSE_DECODER);
                }
                Some(MultipartResponsePlan::Stream { .. }) => {
                    helper_names.insert(MULTIPART_STREAM_DECODER);
                }
                None => {}
            }
        }
    }
    if plan_decodes_sse(plan) {
        helper_names.insert(SSE_DECODER);
    }
    if plan_decodes_event_id(plan) {
        helper_names.insert(SSE_EVENT_ID_DECODER);
    }
    if plan_decodes_sequence(plan) {
        helper_names.insert(SEQUENCE_DECODER);
    }
    if plan_reads_raw_stream(plan) {
        helper_names.insert(RAW_STREAM_READER);
    }
    if let Some(body) = &plan.body_plan {
        for_each_stream_kind(body, &mut |kind| {
            helper_names.insert(sequence_encoder(kind).1);
        });
    }
    if !helper_names.is_empty() {
        output.push_str("import { ");
        output.push_str(&helper_names.into_iter().collect::<Vec<_>>().join(", "));
        output.push_str(" } from ");
        output.push_str(&render_ts_string(&relative_import(
            self_path,
            &[model.dirs.runtime, "serialize"],
            &extension,
        )));
        output.push_str(";\n");
    }
    // The kernel entry points plus whichever body encoders this operation's descriptor names,
    // written in the table's order so adding an encoder cannot reorder the clause run to run.
    let mut transport_values = [false; TRANSPORT_VALUE_IMPORTS.len()];
    transport_values[transport_import_index("execute")] = true;
    // `executeOrThrow` only appears when nothing is bound. A validated or converting operation's
    // orThrow variant delegates to `unwrap` over its own base function instead, so importing the
    // runtime entry point unconditionally leaves it unread — which is an error in a consumer
    // project compiling generated code under `noUnusedLocals`.
    if !(validation_binding || binds_transform) {
        transport_values[transport_import_index("executeOrThrow")] = true;
    }
    if !plan.auth_plan.is_empty() {
        transport_values[transport_import_index("authAlternatives")] = true;
        for alternative in &plan.auth_plan {
            for scheme in alternative {
                transport_values[transport_import_index(credential_applier_name(&scheme.kind))] =
                    true;
            }
        }
    }
    if let Some(querystring) = &plan.querystring_plan {
        transport_values[transport_import_index(querystring_encoder_name(&querystring.encoding))] =
            true;
    }
    if let Some(body) = &plan.body_plan {
        mark_body_encoders(body, &mut transport_values);
        if body_is_optional(operation) {
            transport_values[transport_import_index("optionalBody")] = true;
        }
    }
    if request_checks.iter().any(|check| check.upload.is_some()) {
        transport_values[transport_import_index("selectsUploadMedia")] = true;
    }
    if request_checks
        .iter()
        .any(|check| check.access.starts_with("positionalPartValues("))
    {
        transport_values[transport_import_index("positionalPartValues")] = true;
    }
    output.push_str("import {");
    for (index, name) in TRANSPORT_VALUE_IMPORTS.iter().enumerate() {
        if transport_values[index] {
            output.push(' ');
            output.push_str(name);
            output.push(',');
        }
    }
    output.pop();
    if imports_client_certificate {
        output.push_str(", type AmbientClientCertificate");
    }
    if imports_cookie_credential {
        output.push_str(", type AmbientCookieCredential");
    }
    if imports_basic_credential {
        output.push_str(", type BasicCredential");
    }
    output.push_str(", type CallOptions, type OperationDescriptor, type Transport } from ");
    output.push_str(&render_ts_string(&relative_import(
        self_path,
        &[model.dirs.runtime, "transport"],
        &extension,
    )));
    output.push_str(";\n");
    if validation_binding {
        write_validator_imports(
            &mut output,
            &request_checks,
            &response_checks,
            &event_checks,
            &ValidatorModule {
                from_file: self_path,
                artifact: validation_artifact_dir(model),
                file_base,
                extension: &extension,
            },
        );
    }
    // The operation's own codec module, one import for both directions: the encoder the request
    // conversion calls, every decoder its converting response branches call, and the per-event
    // decoder each converting event stream hands the runtime.
    // One decoder per declared response and per converting event stream, plus at most one encoder,
    // so the names are distinct by construction; sorting is the only thing the emitted order needs.
    let mut codec_names = response_transforms
        .iter()
        .map(|transform| transform.decoder.clone())
        .chain(
            response_transforms
                .iter()
                .filter_map(|transform| transform.reviver.clone()),
        )
        .chain(
            event_checks
                .iter()
                .filter_map(|check| check.pair.as_ref())
                .map(|pair| format!("decode{pair}")),
        )
        .chain(
            event_checks
                .iter()
                .filter(|check| check.lossless)
                .filter_map(|check| check.pair.as_ref())
                .map(|pair| format!("revive{pair}")),
        )
        .chain(
            slot_codecs
                .iter()
                .map(|codec| format!("encode{}", codec.name)),
        )
        .chain(part_codecs.iter().flat_map(|codec| {
            [
                format!("decode{}", codec.name),
                format!("revive{}", codec.name),
            ]
        }))
        .collect::<Vec<_>>();
    if request_transforms {
        codec_names.push(format!("encode{stem}Input"));
    }
    codec_names.sort_unstable();
    if !codec_names.is_empty() {
        output.push_str(&format!("import {{ {} }} from ", codec_names.join(", ")));
        output.push_str(&render_ts_string(&relative_import(
            self_path,
            &[model.dirs.client, TRANSFORM_SUBDIR, "operations", file_base],
            &extension,
        )));
        output.push_str(";\n");
    }
    // The client runtime never imports the transform kernel, so the reviver a lossless entry parses with reaches it through the descriptor, imported only where one renders it.
    if renders_lossless_reviver(model, plan, &event_checks, &part_codecs) {
        output.push_str(&format!(
            "import {{ {LOSSLESS_INT64_REVIVER_IMPORT} }} from "
        ));
        output.push_str(&render_ts_string(&relative_import(
            self_path,
            &[model.dirs.client, TRANSFORM_SUBDIR, "runtime"],
            &extension,
        )));
        output.push_str(";\n");
    }
    output.push('\n');

    write_source_metadata(&mut output, &operation.source, 0);
    write_client_operation_tsdoc(
        &mut output,
        operation,
        &model.config.documentation,
        ClientDocKind::Declaration,
        unchecked_response,
        streamed,
        &decoding_notes,
    );
    output.push_str("export type ");
    output.push_str(&stem);
    output.push_str("Input = ");
    output.push_str(&input);
    output.push_str(";\n\n");

    if let Some(input_wire) = &input_wire {
        write_source_metadata(&mut output, &operation.source, 0);
        output.push_str("export type ");
        output.push_str(&stem);
        output.push_str("InputWire = ");
        output.push_str(input_wire);
        output.push_str(";\n\n");
    }

    output.push_str(&entry_pairs);
    write_source_metadata(&mut output, &operation.source, 0);
    write_client_operation_tsdoc(
        &mut output,
        operation,
        &model.config.documentation,
        ClientDocKind::Declaration,
        unchecked_response,
        streamed,
        &decoding_notes,
    );
    output.push_str(&result_type);
    output.push('\n');

    output.push_str(&render_call_args(&plan.auth_plan, auth_enforcement, &stem));
    output.push('\n');

    for check in &event_checks {
        if let Some(envelope) = &check.envelope {
            write_envelope_check(&mut output, envelope);
            output.push('\n');
        }
        write_event_check(&mut output, check);
        output.push('\n');
    }
    for codec in &part_codecs {
        write_part_check(&mut output, codec);
        output.push('\n');
    }

    write_source_metadata(&mut output, &operation.source, 0);
    write_descriptor(
        &mut output,
        model,
        operation,
        plan,
        allocated_name,
        DescriptorHooks {
            event_checks: &event_checks,
            response_transforms: &response_transforms,
            slot_codecs: &slot_codecs,
            part_codecs: &part_codecs,
        },
    );
    output.push('\n');

    write_source_metadata(&mut output, &operation.source, 0);
    write_client_operation_tsdoc(
        &mut output,
        &function_docs_operation,
        &model.config.documentation,
        ClientDocKind::ResultFunction,
        unchecked_response,
        streamed,
        &decoding_notes,
    );
    output.push_str("export async function ");
    output.push_str(allocated_name);
    output.push_str("<S extends string = never>(transport: Transport<S>, input: ");
    output.push_str(&stem);
    output.push_str("Input, ...args: ");
    output.push_str(&stem);
    output.push_str("CallArgs<S>): Promise<");
    output.push_str(&stem);
    output.push_str("Result> {\n");
    output.push_str(&result_function_body(
        &stem,
        &request_checks,
        &response_checks,
        request_transforms,
        dispatch_root,
        &response_transforms,
    ));
    output.push_str("}\n\n");

    write_source_metadata(&mut output, &operation.source, 0);
    write_client_operation_tsdoc(
        &mut output,
        &function_docs_operation,
        &model.config.documentation,
        ClientDocKind::ThrowFunction,
        unchecked_response,
        streamed,
        &decoding_notes,
    );
    output.push_str("export async function ");
    output.push_str(allocated_name);
    output.push_str("OrThrow<S extends string = never>(transport: Transport<S>, input: ");
    output.push_str(&stem);
    output.push_str("Input, ...args: ");
    output.push_str(&stem);
    output.push_str("CallArgs<S>): Promise<");
    output.push_str(&envelope_type);
    output.push_str("> {\n");
    // A conversion binds the same way a validator does: the orThrow variant delegates to the base
    // function so the throw happens after the conversion, not around it.
    output.push_str(&throw_function_body(
        allocated_name,
        &stem,
        validation_binding || binds_transform,
    ));
    output.push_str("}\n");
    output
}

// --- generated validation binding --------------------------------------------------------------

/// One request-position value the operation checks before dispatch: its `input` accessor, the
/// per-operation validator to call, and the wire-rooted base path issues carry.
struct RequestCheck {
    access: String,
    validator: String,
    base_path: String,
    /// Skip the call when the value is `undefined`, mirroring the transport's serialization
    /// presence test (`input[name] === undefined` is never serialized, so it is never validated).
    guarded: bool,
    /// The value a guarded check tests for `null` and `undefined` instead of testing `access` for `undefined`: the optional body the parts of a body ordered by position are read from.
    presence: Option<String>,
    /// The condition of the block the check sits in, shared with the checks around it: the presence of a required form or positional body, or the `contentType` test selecting one arm of a content-discriminated body, which doubles as that arm's presence guard.
    scope: Option<String>,
    /// For every slot past the prefix of a body ordered by position: the elements the check runs once per element of, `access` and `base_path` reading `item` and its `index` among them.
    each: Option<EachElement>,
    /// For a part whose media mix text and bytes: the `selectsUploadMedia` call that is true when the caller's `contentType` selects a byte media, whose upload the schema does not describe, so the check is skipped.
    upload: Option<String>,
}

/// The elements past the prefix of a body ordered by position. A tuple's `slice` widens its element type to every slot's, so they are taken by rest destructuring, which keeps the rest slot's type.
struct EachElement {
    /// `const [, , ...bodyItems] = input.body;`, absent when the prefix is empty and the body is the array itself.
    declaration: Option<String>,
    /// The array the check iterates.
    elements: String,
}

/// One JSON body validator call inside a documented branch: which `contentType` selects it (absent
/// when the branch is not content-type-discriminated, so the call is unguarded), the validator to
/// call, and which side of the branch carries the body.
struct BodyCheck {
    content_type: Option<String>,
    validator: String,
    body: ResponseBody,
}

/// Which side of a documented `response` branch carries the decoded JSON body to validate.
#[derive(Clone, Copy)]
pub(super) enum ResponseBody {
    /// A 2xx branch: the body lives in `result.data`.
    Data,
    /// A documented non-2xx branch: the body lives in `result.error`.
    Error,
    /// A `default` branch spans both, so `result.ok` selects the field at runtime.
    Both,
}

/// One documented response branch the operation checks after dispatch: an optional JSON body
/// validator call and/or an optional header validator call, both feeding the same
/// `responseIssues` buffer inside the branch's `if (result.match === ...)` arm. At least one of
/// the two is always present — a branch with neither never reaches the emitted checks.
struct ResponseCheck {
    /// The rendered `outcome` literal this branch is keyed on — the same value the result union's
    /// arm carries, so the emitted guard and the emitted arm can never disagree.
    outcome: String,
    body: Vec<BodyCheck>,
    /// The `<...>Headers` validator, called as `validator(result.meta.headers, [], responseIssues)`
    /// after the body check — present exactly when the response declares a header.
    headers_validator: Option<String>,
}

/// `(validate_request, validate_response)` — both false unless a non-off engine is resolved, which
/// keeps the emitted client bytes identical to today for `engine: off`.
/// One documented response branch whose payload the transform layer converts after dispatch.
struct ResponseTransform {
    /// The rendered `outcome` literal, the same value the result union's arm carries.
    outcome: String,
    /// The `contentType` discriminant this codec is selected by, present exactly when the branch
    /// converts entry by entry. Absent means one codec covers the whole branch.
    content_type: Option<String>,
    /// The emitted codec this branch calls, from the operation's own transform module.
    decoder: String,
    /// The path-scoped exact-integer revival this JSON entry hands to the transport.
    reviver: Option<String>,
    /// Which field carries the payload — `default` spans both, so `result.ok` picks at runtime.
    body: ResponseBody,
}

/// What the transform layer converts in one declared response.
pub(super) enum ResponseConversion {
    /// Nothing converts: the branch declares the same payload type on both surfaces.
    None,
    /// One codec converts the status-wide payload, keyed on the alias the types artifact declared
    /// for the whole branch. A branch reaches this only when it declares exactly one media entry —
    /// two would make it content-type discriminated — so the payload the alias names is that
    /// entry's, and the index says which.
    Whole(usize),
    /// One codec per converting media entry, named in the client's own operation module.
    PerEntry(Vec<EntryConversion>),
}

/// One media entry's codec: where it sits in the response's media list, the name its payload types
/// are declared under in the client's own operation module, and which value it converts.
pub(super) struct EntryConversion {
    pub(super) index: usize,
    pub(super) name: String,
    /// Set for an event stream, whose codec converts one event rather than the branch's payload.
    /// The payload is `AsyncIterable<SseEvent<…>>`, which no schema-keyed codec converts, so the
    /// pair this names is the event's — and the runtime calls the codec through the descriptor's
    /// per-event hook instead of the client converting a returned body.
    pub(super) per_event: bool,
}

/// What the transform layer converts in each declared response, in `response_table` order.
///
/// A content-type-discriminated branch renders one payload type per media entry rather than the
/// status-wide alias, so a single status-wide codec could neither accept the narrowed arm's input
/// nor return its output. Those branches convert entry by entry instead: the discriminant the arm
/// already carries selects the codec, and each entry names its own payload pair.
///
/// A multipart-decoded payload is not reachable here. It renders as the object its parts decode to,
/// which is not the shape any schema-keyed codec converts, so
/// `unconvertible_transform_diagnostics` refuses one that would have converted rather than leaving
/// it a wire string under a type that says `Date`. A checked multipart part stream whose parts decode as their media types write them is converted part by part instead, through the per-event hook, since each part then decodes to the value its item schema describes.
pub(super) fn response_conversions(
    model: &EmissionModel<'_>,
    plan: &OperationPlan,
    stem: &str,
) -> Vec<ResponseConversion> {
    if !model.transform_facts().enabled() {
        return Vec::new();
    }
    plan.response_table
        .iter()
        .map(|response| {
            if !matches!(response.payload, PayloadDisposition::Payload) {
                return ResponseConversion::None;
            }
            // JSON only, matching the types artifact's own twin rule: a `text/plain` payload stays a
            // string on both surfaces, declares no wire twin, and gets no codec, so binding one here
            // would name two symbols that were never emitted.
            // Keyed on the decoder, so a streaming-marked `+json` entry — `+json` by essence, a byte
            // stream by payload — is excluded here exactly as it is in the types artifact's twin
            // rule. Binding a codec to one would convert a `ReadableStream`, and would name a wire
            // twin the types artifact never declared.
            let converts = |entry: &ResponseMediaPlan| {
                entry.multipart.is_none()
                    && entry.decoder == DecoderClass::Json
                    && model.transform_facts().reaches(&entry.schema)
            };
            // An event stream's codec converts one event, and the status-wide alias names the
            // stream rather than the event — so a converting event entry is named per entry even on
            // a branch that carries no `contentType` discriminant, where `Whole` would otherwise
            // apply. Streaming-marked entries of the JSON family are excluded by the decoder for
            // the same reason they are above: their payload is bytes, not events.
            // A multipart stream converts each part where its parts are checked and decoded as their media types write them, as a JSON sequence converts each item: the codec runs on the value its item schema describes, before a declared part header wraps it. Any other converting item schema is refused instead (OASTS4302).
            let converts_events = |entry: &ResponseMediaPlan| {
                checks_stream_items(entry)
                    && !matches!(
                        entry.multipart,
                        Some(MultipartResponsePlan::Stream {
                            converts: false,
                            ..
                        })
                    )
                    && model.transform_facts().reaches(&entry.schema)
            };
            if !response.content_type_discriminated && !response.media.iter().any(&converts_events)
            {
                let entry = response.media.iter().position(&converts);
                return match entry {
                    Some(entry) if !renders_payload_inline(response) => {
                        ResponseConversion::Whole(entry)
                    }
                    _ => ResponseConversion::None,
                };
            }
            // Named over every declared entry rather than only the converting ones, because the
            // names live in the arm space: one arm per media entry, converting or not. The
            // validators artifact tags the JSON subset instead, so a response mixing JSON with
            // another media type can tag the same entry differently in the two artifacts — each is
            // internally consistent, which is what the emitted code needs.
            let media = response
                .media
                .iter()
                .map(|entry| entry.media.as_str())
                .collect::<Vec<_>>();
            let names = response_media_names(&response_type_name(stem, response), &media);
            let entries = response
                .media
                .iter()
                .zip(names)
                .enumerate()
                .filter_map(|(index, (entry, name))| {
                    // `Event` distinguishes the pair from the entry's own payload, which an event
                    // entry still declares wherever the branch renders its arms inline.
                    if let Some(stream) = entry.decoder.stream()
                        && converts_events(entry)
                    {
                        Some(EntryConversion {
                            index,
                            name: format!("{}{}", name.name, stream.item_noun()),
                            per_event: true,
                        })
                    } else if converts(entry) {
                        Some(EntryConversion {
                            index,
                            name: name.name,
                            per_event: false,
                        })
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>();
            if entries.is_empty() {
                ResponseConversion::None
            } else {
                ResponseConversion::PerEntry(entries)
            }
        })
        .collect()
}

/// The conversion one media entry declares, whatever it converts.
fn entry_conversion(
    conversion: Option<&ResponseConversion>,
    index: usize,
) -> Option<&EntryConversion> {
    match conversion {
        Some(ResponseConversion::PerEntry(entries)) => {
            entries.iter().find(|entry| entry.index == index)
        }
        _ => None,
    }
}

/// The name one media entry's payload pair is declared under, or `None` when that entry does not
/// convert and keeps the type it renders inline on both surfaces.
///
/// An event entry answers `None` too: its payload is the stream, which is the same declaration on
/// both surfaces because the runtime converts each event before yielding it. What it declares a
/// pair for is the event, which `event_pair_alias` names.
fn entry_payload_alias(conversion: Option<&ResponseConversion>, index: usize) -> Option<&str> {
    entry_conversion(conversion, index)
        .filter(|entry| !entry.per_event)
        .map(|entry| entry.name.as_str())
}

/// The name one media entry's *event* pair is declared under, for an entry whose codec the runtime
/// calls once per yielded event.
fn event_pair_alias(conversion: Option<&ResponseConversion>, index: usize) -> Option<&str> {
    entry_conversion(conversion, index)
        .filter(|entry| entry.per_event)
        .map(|entry| entry.name.as_str())
}

/// Whether the request surface carries a value the transform layer converts, and so binds an
/// encode call before dispatch.
///
/// A caller-serialized parameter is excluded: its input is the caller's own pre-serialized string,
/// so there is no application value to convert. Every body shape this cannot carry is refused by
/// `unconvertible_transform_diagnostics` rather than left to convert silently.
///
/// The transform emitter reads this rather than restating it: it decides on the same condition
/// whether to export the encoder this module imports, and two independently written answers would
/// disagree as a compile error in the emitted code rather than as a failing test here.
pub(super) fn request_transform_binding(model: &EmissionModel<'_>, plan: &OperationPlan) -> bool {
    if !model.transform_facts().enabled() {
        return false;
    }
    plan.param_plans
        .iter()
        .any(|parameter| parameter_transforms(model, parameter))
        || plan
            .querystring_plan
            .as_ref()
            .is_some_and(|querystring| querystring_transforms(model, querystring))
        || request_body_transforms(model, plan.body_plan.as_ref())
}

/// Whether a querystring carries an application value the operation encoder converts. A JSON value converts as a JSON content parameter does, int64 included; text converts its date/time leaves as a schema parameter does; form fields convert as a urlencoded body's do.
pub(super) fn querystring_transforms(model: &EmissionModel<'_>, plan: &QuerystringPlan) -> bool {
    match &plan.encoding {
        QuerystringEncoding::FormUrlencoded { fields } => fields
            .iter()
            .any(|field| form_field_transforms(model, field)),
        QuerystringEncoding::Json => model.transform_facts().reaches(&plan.schema),
        QuerystringEncoding::Text => reaches_non_integer_transform(model, &plan.schema),
        QuerystringEncoding::CallerSerialized => false,
    }
}

pub(super) fn reaches_non_integer_transform(
    model: &EmissionModel<'_>,
    schema: &SchemaNode,
) -> bool {
    [
        TransformKind::DateTimeDate,
        TransformKind::DateTimeInstant,
        TransformKind::DatePlainDate,
    ]
    .into_iter()
    .any(|kind| model.transform_facts().reaches_kind(schema, kind))
}

pub(super) fn parameter_transforms(model: &EmissionModel<'_>, parameter: &ParameterPlan) -> bool {
    if parameter.caller_serialized {
        return false;
    }
    if parameter_encodes_int64(parameter) {
        model.transform_facts().reaches(&parameter.schema)
    } else {
        reaches_non_integer_transform(model, &parameter.schema)
    }
}

pub(super) fn parameter_encodes_int64(parameter: &ParameterPlan) -> bool {
    parameter.resolved.helper.is_content_json()
}

/// Whether a request body carries an application value the operation encoder converts.
pub(super) fn request_body_transforms(model: &EmissionModel<'_>, plan: Option<&BodyPlan>) -> bool {
    match plan {
        Some(BodyPlan::Json {
            schema: Some(schema),
            ..
        }) => model.transform_facts().reaches(schema),
        Some(BodyPlan::FormUrlencoded { fields, .. } | BodyPlan::Multipart { fields, .. }) => {
            fields
                .iter()
                .any(|field| form_field_transforms(model, field))
        }
        Some(BodyPlan::ContentTypeDiscriminated { arms, .. }) => arms
            .iter()
            .any(|arm| request_body_transforms(model, Some(&arm.plan))),
        _ => false,
    }
}

/// Whether one rendered form field carries its schema value rather than a binary upload handle.
pub(super) fn form_field_transforms(model: &EmissionModel<'_>, field: &FormFieldPlan) -> bool {
    if field.is_binary_upload() {
        return false;
    }
    if form_field_encodes_int64(field) {
        model.transform_facts().reaches(&field.schema)
    } else {
        reaches_non_integer_transform(model, &field.schema)
    }
}

/// Whether the operation encoder converts this field's int64 leaves, which it does for a field by name whose media are all JSON.
/// A nested multipart part frames its own parts, and a part by position is sent as the caller supplies it, so the int64 leaves of either are converted, where a JSON payload carries them, by the part codecs `request_slot_codecs` plans instead.
pub(super) fn form_field_encodes_int64(field: &FormFieldPlan) -> bool {
    field.nested.is_none()
        && field.position == PartPosition::ByName
        && field.serialization.content_media().is_some_and(|media| {
            media
                .payloads
                .iter()
                .all(|payload| *payload == PayloadKind::Json)
        })
}

/// Whether a field sends JSON under some media and another payload under another: a part sent by its value, or one whose media list JSON beside text or bytes.
pub(super) fn mixes_json_and_non_json(field: &FormFieldPlan) -> bool {
    matches!(field.serialization, FieldSerializationPlan::ByValue { .. })
        || field.serialization.content_media().is_some_and(|media| {
            media.payloads.contains(&PayloadKind::Json)
                && media
                    .payloads
                    .iter()
                    .any(|payload| *payload != PayloadKind::Json)
        })
}

/// Whether a part's or an item's value reaches an int64 and nothing else a codec converts, so its own codec writes the exact digits; one that reaches a date/time transform too is refused instead (OASTS4302).
pub(super) fn slot_encodes_int64(model: &EmissionModel<'_>, schema: &SchemaNode) -> bool {
    model
        .transform_facts()
        .reaches_kind(schema, TransformKind::IntegerBigInt)
        && !reaches_non_integer_transform(model, schema)
}

/// Whether the items of an OpenAPI 3.2 sequential request body are converted one by one before they are framed: a JSON Lines or JSON text sequence item, or an event's JSON data, that `slot_encodes_int64` holds for.
pub(crate) fn request_items_encode_int64(
    model: &EmissionModel<'_>,
    kind: SequenceKind,
    schema: &SchemaNode,
) -> bool {
    matches!(
        kind,
        SequenceKind::JsonLines | SequenceKind::JsonSeq | SequenceKind::SseJson
    ) && slot_encodes_int64(model, schema)
}

/// The axis a sequential request body's items are typed on: the application axis where `request_items_encode_int64` converts them, and otherwise the wire axis, since nothing converts them.
pub(crate) fn request_items_axis(
    model: &EmissionModel<'_>,
    kind: SequenceKind,
    schema: &SchemaNode,
) -> TypeAxis {
    if request_items_encode_int64(model, kind, schema)
        || request_items_frame_int64(model, kind, schema)
    {
        TypeAxis::Application
    } else {
        TypeAxis::Wire
    }
}

/// Whether the items of an OpenAPI 3.2 text-data event request body reach an int64 only where the frame encoder writes a `bigint`: the `id`, written as its digits, or a property it drops. No codec runs on such an item, so it is typed on the application axis and sent as supplied.
pub(crate) fn request_items_frame_int64(
    model: &EmissionModel<'_>,
    kind: SequenceKind,
    schema: &SchemaNode,
) -> bool {
    matches!(kind, SequenceKind::SseText { .. })
        && model.text_event_int64(schema) == Some(TextEventInt64::Written)
}

/// One request part or item codec, run by the runtime on a value just before `JSON.stringify` writes it.
pub(super) struct SlotCodec<'plan> {
    pub(super) slot: CodecSlot<'plan>,
    /// The pair's application name, `{Stem}InputPart{k}`, `{Stem}InputItem{k}` or `{Stem}InputEvent{k}`; the codec is `encode{name}` and the wire twin `{name}Wire`.
    pub(super) name: String,
    /// The schema the codec converts, which an item of a field repeated by name may resolve through a component.
    pub(super) schema: SchemaNode,
    /// Where a failed conversion points when no leaf names a position.
    pub(super) source: &'plan SourceRef,
}

#[derive(Clone, Copy)]
pub(super) enum CodecSlot<'plan> {
    /// A part: a field by name, a slot by position or a stream's slot, at any depth of nesting. Its codec runs on the part body when the part is sent as JSON, one item of a field repeated by name.
    Part(&'plan FormFieldPlan),
    /// A sequential body's items: each item of a JSON Lines or JSON text sequence body, or each event's data.
    Items(&'plan StreamItems),
}

impl SlotCodec<'_> {
    /// Whether this is the codec of `field`, the very plan the descriptor writer is at.
    pub(super) fn converts_part(&self, field: &FormFieldPlan) -> bool {
        matches!(self.slot, CodecSlot::Part(planned) if std::ptr::eq(planned, field))
    }

    /// Whether this is the codec of `items`, the very plan the descriptor writer is at.
    pub(super) fn converts_items(&self, items: &StreamItems) -> bool {
        matches!(self.slot, CodecSlot::Items(planned) if std::ptr::eq(planned, items))
    }
}

/// The part and item codecs of an operation's request body, in plan order, content-type-discriminated arms included; `k` counts from 0 per noun, so the names are deterministic and arms cannot collide.
/// A field by name converts through the operation encoder unless it mixes JSON with another payload (`mixes_json_and_non_json`), where only its JSON payload converts. A part by position, a stream's part and every part of a nested multipart part get a codec wherever they can be sent as JSON.
/// The client module declares each pair and names its codec in the descriptor, and the transform module exports the codec, both from this one plan, so the two cannot disagree.
pub(super) fn request_slot_codecs<'plan>(
    model: &EmissionModel<'_>,
    plan: &'plan OperationPlan,
    stem: &str,
) -> Vec<SlotCodec<'plan>> {
    let mut planner = SlotCodecPlanner {
        model,
        stem,
        codecs: Vec::new(),
        parts: 0,
        items: 0,
        events: 0,
    };
    if model.transform_facts().enabled()
        && let Some(body) = &plan.body_plan
    {
        planner.body(body);
    }
    planner.codecs
}

struct SlotCodecPlanner<'model, 'input, 'plan, 'stem> {
    model: &'model EmissionModel<'input>,
    stem: &'stem str,
    codecs: Vec<SlotCodec<'plan>>,
    parts: usize,
    items: usize,
    events: usize,
}

impl<'plan> SlotCodecPlanner<'_, '_, 'plan, '_> {
    fn body(&mut self, plan: &'plan BodyPlan) {
        match plan {
            BodyPlan::Multipart { fields, .. } => {
                for field in fields {
                    if field.nested.is_some() || mixes_json_and_non_json(field) {
                        self.part(field);
                    }
                }
            }
            BodyPlan::PositionalMultipart { parts, .. } => self.positional(parts),
            BodyPlan::MultipartSequence { part, .. } => self.part(&part.value),
            BodyPlan::TopLevelStream {
                items: Some(items),
                source,
                ..
            }
            | BodyPlan::Sequence { items, source, .. } => {
                if request_items_encode_int64(self.model, items.kind, &items.schema) {
                    let (noun, count) = if items.kind == SequenceKind::SseJson {
                        ("Event", &mut self.events)
                    } else {
                        ("Item", &mut self.items)
                    };
                    let name = format!("{}Input{noun}{count}", self.stem);
                    *count += 1;
                    self.codecs.push(SlotCodec {
                        slot: CodecSlot::Items(items),
                        name,
                        schema: items.schema.clone(),
                        source,
                    });
                }
            }
            BodyPlan::ContentTypeDiscriminated { arms, .. } => {
                for arm in arms {
                    self.body(&arm.plan);
                }
            }
            BodyPlan::Json { .. }
            | BodyPlan::TopLevelText { .. }
            | BodyPlan::TopLevelBinary { .. }
            | BodyPlan::TopLevelStream { items: None, .. }
            | BodyPlan::FormUrlencoded { .. } => {}
        }
    }

    fn positional(&mut self, parts: &'plan PositionalPartsPlan) {
        for part in parts.prefix.iter().chain(&parts.rest) {
            self.part(&part.value);
        }
    }

    /// A part the operation encoder does not convert: its own parts where it nests a multipart body, and otherwise its value where it can be sent as JSON.
    fn part(&mut self, field: &'plan FormFieldPlan) {
        match &field.nested {
            Some(NestedPartsPlan::Positional(parts)) => return self.positional(parts),
            Some(NestedPartsPlan::Named(fields)) => {
                for field in fields {
                    self.part(field);
                }
                return;
            }
            None => {}
        }
        let takes_json = match &field.serialization {
            FieldSerializationPlan::ByValue { .. } => true,
            FieldSerializationPlan::Content { media, .. } => {
                media.payloads.contains(&PayloadKind::Json)
            }
            FieldSerializationPlan::Style { .. } => false,
        };
        let schema = part_codec_schema(self.model, field);
        if takes_json && slot_encodes_int64(self.model, schema) {
            self.codecs.push(SlotCodec {
                slot: CodecSlot::Part(field),
                name: format!("{}InputPart{}", self.stem, self.parts),
                schema: schema.clone(),
                source: &field.source,
            });
            self.parts += 1;
        }
    }
}

/// The schema one part of a field carries: an item of a field repeated by name, which the runtime splits into one part per item, and the field's own schema otherwise.
pub(super) fn part_codec_schema<'a>(
    model: &'a EmissionModel<'_>,
    field: &'a FormFieldPlan,
) -> &'a SchemaNode {
    match field.position {
        PartPosition::ByName => {
            schema_array_items(model, &field.schema, &mut HashSet::new()).unwrap_or(&field.schema)
        }
        PartPosition::ByPosition => &field.schema,
    }
}

/// One JSON part of a multipart response decoded by name or by position whose value reaches an int64: the runtime parses it again with the lossless reviver and calls `check{name}` on both parses, which revives with `revive{name}` and decodes with `decode{name}`.
pub(super) struct ResponsePartCodec<'plan> {
    pub(super) response_index: usize,
    pub(super) media_index: usize,
    /// The very plan the descriptor writer renders the hook on.
    pub(super) shape: &'plan MultipartResponseShape,
    /// The pair's application name, `{Entry}Part{k}`, where `{Entry}` names the entry as its per-entry pair would be named (`response_media_names`); the wire twin is `{name}Wire`.
    pub(super) name: String,
    /// The schema of one part's value: an item of a part repeated by name, and the part's own schema otherwise.
    pub(super) schema: SchemaNode,
    pub(super) source: &'plan SourceRef,
}

impl ResponsePartCodec<'_> {
    /// The hook the plan literal names, declared in the client module.
    pub(super) fn check(&self) -> String {
        format!("check{}", self.name)
    }
}

/// The part codecs of an operation's multipart responses decoded by name or by position, in plan order with each nested plan and `additional` in place; `k` counts from 0 per entry, so the names are deterministic.
/// The client module declares each pair and its check and names the check in the plan, and the transform module exports its codecs, both from this one plan.
pub(super) fn response_part_codecs<'plan>(
    model: &EmissionModel<'_>,
    plan: &'plan OperationPlan,
    stem: &str,
) -> Vec<ResponsePartCodec<'plan>> {
    let mut codecs = Vec::new();
    if !model.transform_facts().enabled() {
        return codecs;
    }
    for (response_index, response) in plan.response_table.iter().enumerate() {
        if !matches!(response.payload, PayloadDisposition::Payload) {
            continue;
        }
        let media = response
            .media
            .iter()
            .map(|entry| entry.media.as_str())
            .collect::<Vec<_>>();
        let names = response_media_names(&response_type_name(stem, response), &media);
        for ((media_index, entry), entry_name) in response.media.iter().enumerate().zip(names) {
            let mut shapes = Vec::new();
            match &entry.multipart {
                Some(
                    plan @ (MultipartResponsePlan::Named(_) | MultipartResponsePlan::Positional(_)),
                ) => {
                    collect_hooked_shapes(model, plan, &mut shapes);
                }
                Some(MultipartResponsePlan::Stream { .. }) | None => {}
            }
            for (k, (shape, schema)) in shapes.into_iter().enumerate() {
                codecs.push(ResponsePartCodec {
                    response_index,
                    media_index,
                    shape,
                    name: format!("{}Part{k}", entry_name.name),
                    schema,
                    source: &entry.source,
                });
            }
        }
    }
    codecs
}

/// Every part of `plan` that takes a hook (`hooked_part_schema`), with the schema of its value, in plan order.
fn collect_hooked_shapes<'plan>(
    model: &EmissionModel<'_>,
    plan: &'plan MultipartResponsePlan,
    shapes: &mut Vec<(&'plan MultipartResponseShape, SchemaNode)>,
) {
    for shape in plan.slots() {
        if let Some(nested) = &shape.nested {
            collect_hooked_shapes(model, nested, shapes);
        } else if let Some(schema) = hooked_part_schema(model, shape) {
            shapes.push((shape, schema.clone()));
        }
    }
}

/// Whether a received part may decode as JSON: a JSON part, one classified by its own Content-Type, or one selecting among its declared media where one is JSON. A text or binary part is never JSON-parsed, so it has no lossless parse.
pub(super) fn part_may_decode_json(shape: &MultipartResponseShape) -> bool {
    match shape.payload {
        MultipartResponsePayload::Json | MultipartResponsePayload::Wire => true,
        MultipartResponsePayload::Selected => shape
            .selected
            .iter()
            .any(|(_, payload)| *payload == PayloadKind::Json),
        MultipartResponsePayload::Text | MultipartResponsePayload::Binary => false,
    }
}

/// The schema of one value of a buffered response part that takes a hook: a part that may decode as JSON (fixed, or under a JSON media it selects or its Content-Type names) whose value reaches an int64 and no date/time transform, which stays refused. A part repeated by name takes it once per occurrence, so its schema is the item's.
pub(super) fn hooked_part_schema<'a>(
    model: &'a EmissionModel<'_>,
    shape: &'a MultipartResponseShape,
) -> Option<&'a SchemaNode> {
    if shape.nested.is_some() || !part_may_decode_json(shape) {
        return None;
    }
    let schema = if shape.repeated {
        schema_array_items(model, &shape.schema, &mut HashSet::new()).unwrap_or(&shape.schema)
    } else {
        &shape.schema
    };
    (model
        .transform_facts()
        .reaches_kind(schema, TransformKind::IntegerBigInt)
        && !reaches_non_integer_transform(model, schema))
    .then_some(schema)
}

fn response_transform_bindings(
    model: &EmissionModel<'_>,
    plan: &OperationPlan,
    stem: &str,
    conversions: &[ResponseConversion],
) -> Vec<ResponseTransform> {
    let mut bindings = Vec::new();
    for (response, conversion) in plan.response_table.iter().zip(conversions) {
        let outcome = outcome_literal(response);
        let body = response_body_side(response.kind, &response.match_key);
        match conversion {
            ResponseConversion::None => {}
            ResponseConversion::Whole(index) => bindings.push(ResponseTransform {
                outcome,
                content_type: None,
                decoder: format!("decode{}", response_type_name(stem, response)),
                reviver: model
                    .transform_facts()
                    .reaches_kind(&response.media[*index].schema, TransformKind::IntegerBigInt)
                    .then(|| format!("revive{}", response_type_name(stem, response))),
                body,
            }),
            ResponseConversion::PerEntry(entries) => {
                // An event entry binds no post-execute call: its codec runs inside the runtime, once
                // per yielded event, so by the time the result is in hand it has already converted.
                for entry in entries.iter().filter(|entry| !entry.per_event) {
                    bindings.push(ResponseTransform {
                        outcome: outcome.clone(),
                        content_type: Some(response.media[entry.index].content_type.clone()),
                        decoder: format!("decode{}", entry.name),
                        reviver: model
                            .transform_facts()
                            .reaches_kind(
                                &response.media[entry.index].schema,
                                TransformKind::IntegerBigInt,
                            )
                            .then(|| format!("revive{}", entry.name)),
                        body,
                    });
                }
            }
        }
    }
    bindings
}

fn validation_flags(model: &EmissionModel<'_>) -> (bool, bool) {
    match model.config.validation.as_ref() {
        Some(validation)
            if matches!(
                validation.engine,
                ValidationEngine::Generated | ValidationEngine::Zod
            ) =>
        {
            (validation.request, validation.response)
        }
        _ => (false, false),
    }
}

/// The artifact directory the bound engine's checks are imported from.
///
/// Both engines expose the same `validate{Name}(value, path, issues)` entry points and the same
/// `Issue` type, so the engine selects a directory and changes nothing else about the emitted body —
/// and because the client forwards the value it already decoded rather than the validator's return,
/// which engine is bound is invisible in `data`.
fn validation_artifact_dir<'model>(model: &'model EmissionModel<'_>) -> &'model str {
    match model.config.validation.as_ref() {
        Some(validation) if validation.engine == ValidationEngine::Zod => model.dirs.zod,
        _ => model.dirs.validators,
    }
}

/// The request-side checks: every parameter in declared order, then the JSON request body. Empty
/// unless request validation is enabled.
fn request_validation_checks(
    model: &EmissionModel<'_>,
    operation: &Operation,
    plan: &OperationPlan,
    stem: &str,
    enabled: bool,
    root: &str,
) -> Vec<RequestCheck> {
    if !enabled {
        return Vec::new();
    }
    let mut checks = Vec::new();
    let names = operation_parameter_validator_names(operation, stem);
    for (index, parameter, _) in planned_parameters(operation, plan) {
        let type_name = &names[index];
        checks.push(RequestCheck {
            access: input_member(
                InputMember::Parameter {
                    location: parameter.location,
                    name: &parameter.name,
                },
                root,
            ),
            validator: format!("validate{type_name}"),
            base_path: format!(
                "[{}, {}]",
                render_ts_string(super::parameter_group_name(parameter.location.into())),
                render_ts_string(&parameter.name)
            ),
            guarded: true,
            presence: None,
            scope: None,
            each: None,
            upload: None,
        });
    }
    // Called exactly where the validator artifacts export one, which is only for a typed value.
    if let Some((type_name, _)) = querystring_validator_position(model, operation, stem) {
        let group = super::parameter_group_name(ParameterGroup::Querystring);
        match plan.querystring_plan.as_ref() {
            // The input wraps a field the way a urlencoded body does, so each field is checked on its own value.
            Some(QuerystringPlan {
                required,
                encoding: QuerystringEncoding::FormUrlencoded { fields },
                ..
            }) if has_wrapped_field(fields) => {
                for position in super::form_field_positions(fields, &type_name, *required) {
                    let repeated_wrapper = wrapper_repetition(model, fields, &position.access);
                    checks.push(RequestCheck {
                        access: body_member_access(
                            &position.access,
                            &input_member(InputMember::Querystring, root),
                            *required,
                            repeated_wrapper,
                        ),
                        base_path: body_member_path(
                            &position.access,
                            &render_ts_string(group),
                            repeated_wrapper,
                        ),
                        validator: format!("validate{}", position.name),
                        guarded: position.guarded,
                        presence: None,
                        scope: None,
                        each: None,
                        upload: None,
                    });
                }
            }
            _ => checks.push(RequestCheck {
                access: input_member(InputMember::Querystring, root),
                validator: format!("validate{type_name}"),
                base_path: format!("[{}]", render_ts_string(group)),
                guarded: true,
                presence: None,
                scope: None,
                each: None,
                upload: None,
            }),
        }
    }
    // A required body is always sent, so it is validated unconditionally; an optional body — or any
    // member reached through one — is skipped when absent, matching the parameter presence rule.
    // Which positions exist, and what each is called, is decided in one place for all three
    // emitters; a position the client cannot reach soundly is declared but never called.
    if let Some(body) = &operation.request_body {
        let body_access = input_member(InputMember::Body, root);
        let body_plan = plan.body_plan.as_ref();
        let whole = BodyRoot {
            access: body_access.clone(),
            required: body.required,
            path: render_ts_string("body"),
            fields: body_plan.and_then(form_fields),
        };
        // The checks of a required form or positional body read through it, so they run only when the caller passed one, leaving a missing or `null` body to the encoder's own refusal.
        let present = matches!(
            body_plan,
            Some(
                BodyPlan::FormUrlencoded { .. }
                    | BodyPlan::Multipart { .. }
                    | BodyPlan::PositionalMultipart { .. }
            )
        )
        .then(|| format!("{body_access} != null"))
        .filter(|_| body.required);
        let arms = body_plan
            .and_then(BodyPlan::discriminated_arms)
            .map_or(&[][..], |(arms, _)| arms);
        for position in request_body_validator_positions(body, body_plan, stem) {
            let check = match &position.arm {
                // The arm's test doubles as the presence guard, optional-chained whether or not the body is required: a missing or `null` body selects no arm.
                // Inside it the arm's payload is read as a body that is the only media; a payload that is not JSON is read through, so it is tested for `null` first.
                Some(media) => {
                    let arm_plan = arms.iter().find(|arm| &arm.media == media);
                    let payload = format!("{body_access}.body");
                    let mut scope =
                        format!("{body_access}?.contentType === {}", render_ts_string(media));
                    // Beside a media range the test cannot narrow the payload to an arm's type, so the members of a payload that is not JSON cannot be read.
                    if body_plan.map_or(MemberChecks::Called, |plan| plan.member_checks(media))
                        == MemberChecks::Declared
                    {
                        continue;
                    }
                    if !matches!(arm_plan.map(|arm| &arm.plan), Some(BodyPlan::Json { .. })) {
                        scope.push_str(&format!(" && {payload} != null"));
                    }
                    let arm = BodyRoot {
                        access: payload,
                        required: true,
                        path: format!("{}, {}", whole.path, render_ts_string("body")),
                        fields: arm_plan.and_then(|arm| form_fields(&arm.plan)),
                    };
                    request_body_check(
                        model,
                        position.access,
                        &position.name,
                        position.guarded,
                        position.uploads,
                        &arm,
                        Some(scope),
                    )
                }
                None => request_body_check(
                    model,
                    position.access,
                    &position.name,
                    position.guarded,
                    position.uploads,
                    &whole,
                    present.clone(),
                ),
            };
            checks.push(check);
        }
    }
    checks
}

/// Where the checks of one request body read it from: the expression that holds it, whether it is always present there, the rendered segments its issue paths start with, and its fields when it is form data.
struct BodyRoot<'a> {
    access: String,
    required: bool,
    path: String,
    fields: Option<&'a [FormFieldPlan]>,
}

/// The fields of a form-data or urlencoded body plan.
fn form_fields(plan: &BodyPlan) -> Option<&[FormFieldPlan]> {
    match plan {
        BodyPlan::FormUrlencoded { fields, .. } | BodyPlan::Multipart { fields, .. } => {
            Some(fields)
        }
        _ => None,
    }
}

/// The check for one request-body validator position, reading the body from `body`, inside the block `scope` opens.
fn request_body_check(
    model: &EmissionModel<'_>,
    access: RequestBodyAccess,
    name: &str,
    guarded: bool,
    uploads: Option<&PartMediaPlan>,
    body: &BodyRoot<'_>,
    scope: Option<String>,
) -> RequestCheck {
    let repeated_wrapper = body
        .fields
        .is_some_and(|fields| wrapper_repetition(model, fields, &access));
    let each = match &access {
        RequestBodyAccess::Items { from, .. } => {
            // An absent body has no elements.
            let array = if body.required {
                body.access.clone()
            } else {
                format!("({} ?? [])", body.access)
            };
            Some(if *from == 0 {
                EachElement {
                    declaration: None,
                    elements: array,
                }
            } else {
                EachElement {
                    declaration: Some(format!(
                        "const [{}...bodyItems] = {array};",
                        ", ".repeat(*from)
                    )),
                    elements: "bodyItems".to_owned(),
                }
            })
        }
        RequestBodyAccess::Whole
        | RequestBodyAccess::Field { .. }
        | RequestBodyAccess::Item { .. }
        | RequestBodyAccess::Parts { .. } => None,
    };
    // The `contentType` a slot's wrapper names, read through the same hops as its `body`.
    let selected_media = match &access {
        RequestBodyAccess::Item { index, key, .. } => Some(slot_member_access(
            slot_element(&body.access, *index, body.required),
            key.as_deref(),
            Some("contentType"),
        )),
        RequestBodyAccess::Items { key, .. } => Some(slot_member_access(
            "item".to_owned(),
            key.as_deref(),
            Some("contentType"),
        )),
        RequestBodyAccess::Whole
        | RequestBodyAccess::Field { .. }
        | RequestBodyAccess::Parts { .. } => None,
    };
    // The parts read from an optional body are checked only when it is present, the body being what the encoder skips; a `null` body is the encoder's to refuse.
    let presence = matches!(access, RequestBodyAccess::Parts { .. })
        .then(|| body.access.clone())
        .filter(|_| !body.required);
    RequestCheck {
        access: body_member_access(&access, &body.access, body.required, repeated_wrapper),
        base_path: body_member_path(&access, &body.path, repeated_wrapper),
        validator: format!("validate{name}"),
        guarded,
        presence,
        scope,
        each,
        upload: uploads
            .zip(selected_media)
            .map(|(media, selected)| upload_selection(&selected, media)),
    }
}

/// The accessor for one request-body validator position, rooted at the dispatched object.
///
/// Every hop that can be absent is optional-chained: the body itself when it is not required, a wrapper object when its field is optional, a repeated wrapper and each of its items, and every member read from an element of a body ordered by position, since a hole or `null` element leaves nothing to read.
/// A guarded check then tests the whole expression, so an absent hop short-circuits to `undefined` and the call is skipped rather than throwing; an unguarded check hands that `undefined` to the validator, which reports it.
fn body_member_access(
    access: &RequestBodyAccess,
    base: &str,
    body_required: bool,
    repeated_wrapper: bool,
) -> String {
    let chain = if body_required { "." } else { "?." };
    match access {
        RequestBodyAccess::Whole => base.to_owned(),
        RequestBodyAccess::Field { key, wrapped } => {
            let property = render_property_key(key);
            // A non-identifier key is bracket-accessed, and a bracket follows the object directly:
            // `x.["k"]` is not TypeScript, while the optional form `x?.["k"]` is.
            let mut access = if property == *key {
                format!("{base}{chain}{key}")
            } else if body_required {
                format!("{base}[{property}]")
            } else {
                format!("{base}?.[{property}]")
            };
            // A repeated wrapper and each of its items are optional-chained whether or not the field is required, since the field type does not stop a caller passing an absent or `null` one, and the validator is what reports it.
            if *wrapped && repeated_wrapper {
                access.push_str("?.map((item) => item?.body)");
            } else if *wrapped {
                access.push_str("?.body");
            }
            access
        }
        RequestBodyAccess::Item {
            index,
            wrapped,
            key,
        } => slot_member_access(
            slot_element(base, *index, body_required),
            key.as_deref(),
            wrapped.then_some("body"),
        ),
        RequestBodyAccess::Items { wrapped, key, .. } => {
            slot_member_access("item".to_owned(), key.as_deref(), wrapped.then_some("body"))
        }
        RequestBodyAccess::Parts { prefix, rest } => {
            let prefix = prefix.iter().map(render_part_read).collect::<Vec<_>>();
            let rest = rest
                .as_ref()
                .map_or_else(|| "null".to_owned(), render_part_read);
            format!(
                "positionalPartValues({base}, [{}], {rest})",
                prefix.join(", ")
            )
        }
    }
}

/// The `PositionalPartRead` literal `positionalPartValues` reads one element's part value by.
fn render_part_read(read: &PartRead) -> String {
    let naming = match &read.naming {
        PartReadNaming::Unnamed => String::new(),
        PartReadNaming::Named(name) => format!("key: {}, ", render_ts_string(name)),
        PartReadNaming::Caller => "caller: true, ".to_owned(),
    };
    format!("{{ {naming}wrapped: {} }}", read.wrapped)
}

/// The element of a prefix slot, read from the body `base`, optional-chained when the body is optional.
fn slot_element(base: &str, index: usize, body_required: bool) -> String {
    if body_required {
        format!("{base}[{index}]")
    } else {
        format!("{base}?.[{index}]")
    }
}

/// A member of a slot read from its element: the member a named part of array-modelled form data keys, then the wrapper member `member` names, `body` for the value a slot's schema describes.
/// Each hop is optional-chained, because the tuple type does not stop a caller passing a hole, `null` or too few elements, and a read through such an element must yield `undefined` for the validator to report instead of throwing.
fn slot_member_access(element: String, key: Option<&str>, member: Option<&str>) -> String {
    let mut access = element;
    if let Some(key) = key {
        let property = render_property_key(key);
        access.push_str("?.");
        if property == key {
            access.push_str(key);
        } else {
            access.push('[');
            access.push_str(&property);
            access.push(']');
        }
    }
    if let Some(member) = member {
        access.push_str("?.");
        access.push_str(member);
    }
    access
}

/// The runtime test of whether `selected` names a byte media of `media`, matched as the encoder matches it, so the check skips exactly the parts the encoder sends as an upload.
fn upload_selection(selected: &str, media: &PartMediaPlan) -> String {
    let admitted = media
        .values
        .iter()
        .map(|value| render_ts_string(value))
        .collect::<Vec<_>>()
        .join(", ");
    let payloads = media
        .payloads
        .iter()
        .map(|payload| render_ts_string(payload.as_str()))
        .collect::<Vec<_>>()
        .join(", ");
    if media.caller_boundary.contains(&true) {
        let flags = render_flags(&media.caller_boundary);
        format!("selectsUploadMedia({selected}, [{admitted}], [{payloads}], [{flags}])")
    } else {
        format!("selectsUploadMedia({selected}, [{admitted}], [{payloads}])")
    }
}

/// Whether a wrapped form field repeats its wrapper, so the accessor unwraps each item's `.body`.
fn wrapper_repetition(
    model: &EmissionModel<'_>,
    fields: &[FormFieldPlan],
    access: &RequestBodyAccess,
) -> bool {
    let RequestBodyAccess::Field { key, wrapped: true } = access else {
        return false;
    };
    fields
        .iter()
        .find(|field| field.name == key.as_str())
        .is_some_and(|field| form_field_render_schema(model, field).repeated)
}

/// The issue path for one request-body or querystring validator position, starting with the rendered segments `group` and mirroring the accessor hop for hop.
fn body_member_path(access: &RequestBodyAccess, group: &str, repeated_wrapper: bool) -> String {
    match access {
        RequestBodyAccess::Whole => format!("[{group}]"),
        RequestBodyAccess::Field { key, wrapped } => {
            let key = render_ts_string(key);
            if *wrapped && !repeated_wrapper {
                format!("[{group}, {key}, \"body\"]")
            } else {
                format!("[{group}, {key}]")
            }
        }
        RequestBodyAccess::Item {
            index,
            wrapped,
            key,
        } => slot_member_path(group, &index.to_string(), key.as_deref(), *wrapped),
        RequestBodyAccess::Items { from, wrapped, key } => {
            let index = if *from == 0 {
                "index".to_owned()
            } else {
                format!("{from} + index")
            };
            slot_member_path(group, &index, key.as_deref(), *wrapped)
        }
        RequestBodyAccess::Parts { .. } => format!("[{group}]"),
    }
}

/// The issue path of a slot's value, rooted at its rendered `group`: its index, the member key of a named part, and `"body"` for a wrapper.
fn slot_member_path(group: &str, index: &str, key: Option<&str>, wrapped: bool) -> String {
    let mut path = format!("[{group}, {index}");
    if let Some(key) = key {
        path.push_str(", ");
        path.push_str(&render_ts_string(key));
    }
    if wrapped {
        path.push_str(", \"body\"");
    }
    path.push(']');
    path
}

/// The response-side checks: each documented branch whose decoded body is JSON and carries an
/// emitted validator, plus — independently — every branch that declares a header. Empty unless
/// response validation is enabled.
fn response_validation_checks(
    plan: &OperationPlan,
    stem: &str,
    enabled: bool,
) -> Vec<ResponseCheck> {
    if !enabled {
        return Vec::new();
    }
    plan.response_table
        .iter()
        .filter_map(|response| {
            let body = body_validation_checks(response, stem);
            let headers_validator = response
                .has_headers
                .then(|| format!("validate{}Headers", response_type_name(stem, response)));
            if body.is_empty() && headers_validator.is_none() {
                return None;
            }
            Some(ResponseCheck {
                outcome: outcome_literal(response),
                body,
                headers_validator,
            })
        })
        .collect()
}

/// The JSON body validator calls for one response branch. Empty when the branch carries no JSON
/// payload at all. A branch that is not content-type-discriminated yields one unguarded call; a
/// discriminated branch yields one call per JSON media entry, each gated on that entry's
/// `contentType`, so the schema that runs is the one the selected entry declared.
///
/// Every entry of this response the validators artifact emitted a validator for, paired with the
/// name it declared that validator under and with the entry's index in the response.
///
/// The list is the naming input, so it has to be the *same* list the validators emitter filters —
/// `media_has_validatable_schema`, which admits a whole JSON value and an event stream's per-event
/// schema and refuses a raw stream. Filtering a subset here and naming from it would tag the same
/// entry differently in the two artifacts, and this module would import a name that was never
/// emitted. The two naming cases mirror that emitter as well: one entry keeps the plain
/// `validate{Stem}Response{Suffix}` name, and two or more are tagged by media.
fn response_validator_names<'plan>(
    response: &'plan ResponsePlan,
    stem: &str,
) -> Vec<(usize, &'plan ResponseMediaPlan, String)> {
    if !matches!(response.payload, PayloadDisposition::Payload) {
        return Vec::new();
    }
    let validated = response
        .media
        .iter()
        .enumerate()
        .filter(|(_, media)| media.decoder == DecoderClass::Json || checks_stream_items(media))
        .collect::<Vec<_>>();
    if validated.is_empty() {
        return Vec::new();
    }
    let media_names = validated
        .iter()
        .map(|(_, media)| media.media.as_str())
        .collect::<Vec<_>>();
    let base = response_type_name(stem, response);
    let names = response_media_names(&format!("validate{base}"), &media_names);
    validated
        .into_iter()
        .zip(names)
        .map(|((index, media), name)| (index, media, name.name))
        .collect()
}

/// Whether a streaming entry checks each of its items, as `media_has_validatable_schema` decides for the validators and Zod artifacts: every stream of items does, except a multipart stream whose parts are not checked (`multipart_item_checked`).
fn checks_stream_items(media: &ResponseMediaPlan) -> bool {
    media.decoder.stream().is_some_and(StreamKind::checks_items)
        && !matches!(
            media.multipart,
            Some(MultipartResponsePlan::Stream { checked: false, .. })
        )
}

/// The post-execute checks: the buffered entries only. An event stream is checked once per event
/// inside the runtime instead, because its schema describes an event and not the body.
fn body_validation_checks(response: &ResponsePlan, stem: &str) -> Vec<BodyCheck> {
    let json = response_validator_names(response, stem)
        .into_iter()
        .filter(|(_, media, _)| media.decoder == DecoderClass::Json)
        .collect::<Vec<_>>();
    if json.is_empty() {
        return Vec::new();
    }
    let body = response_body_side(response.kind, &response.match_key);
    if !response.content_type_discriminated {
        // The planner sets this flag false only for a single concrete media entry; the non-empty
        // JSON subset checked above is therefore exactly one entry.
        return vec![BodyCheck {
            content_type: None,
            validator: json.into_iter().next().expect("one JSON media entry").2,
            body,
        }];
    }
    json.into_iter()
        .map(|(_, media, validator)| BodyCheck {
            content_type: Some(media.content_type.clone()),
            validator,
            body,
        })
        .collect()
}

/// One event stream's per-event pipeline: which media entry it belongs to, the validator it calls
/// and the codec it applies — either may be absent — and the name of the function the operation
/// module declares to wrap them.
pub(super) struct EventCheck {
    pub(super) response_index: usize,
    pub(super) media_index: usize,
    pub(super) validator: Option<String>,
    /// The event pair this converts between, absent when the representation converts nothing this
    /// schema reaches. `decode{pair}` is the codec and `{pair}Wire` the value it accepts.
    pub(super) pair: Option<String>,
    pub(super) function: String,
    /// The check of an OpenAPI 3.2 JSON-data event's envelope, run on each framed event before its `data` is decoded: the validator it calls and the function declared to wrap it. Present only where response validation is on.
    pub(super) envelope: Option<EnvelopeCheck>,
    /// Whether the event pair reaches an int64, so the entry's descriptor carries the transform kernel's `losslessInt64Reviver` and the check takes the lossless value as its second argument, revives with `revive{pair}`, and validates and decodes what that returns.
    pub(super) lossless: bool,
}

pub(super) struct EnvelopeCheck {
    pub(super) validator: String,
    pub(super) function: String,
}

/// The per-event pipelines this operation declares: one per event stream that validates its events,
/// converts them, or both.
///
/// The two halves are independent — response validation is a config switch and a conversion follows
/// from the representation the schema reaches — so this is keyed on their union rather than on
/// either one. The runtime calls the wrapper once per yielded event, before the event reaches the
/// consumer and before the progress counter moves, which is the position the contract puts per-item
/// checking at.
fn event_pipelines(
    model: &EmissionModel<'_>,
    plan: &OperationPlan,
    stem: &str,
    validate: bool,
    conversions: &[ResponseConversion],
) -> Vec<EventCheck> {
    plan.response_table
        .iter()
        .enumerate()
        .flat_map(|(response_index, response)| {
            let validators = if validate {
                response_validator_names(response, stem)
            } else {
                Vec::new()
            };
            response
                .media
                .iter()
                .enumerate()
                .filter_map(|(media_index, media)| {
                    let stream = media.decoder.stream()?;
                    checks_stream_items(media).then_some((media_index, stream))
                })
                .filter_map(move |(media_index, stream)| {
                    let schema = &response.media[media_index].schema;
                    let validator = validators
                        .iter()
                        .find(|(index, _, _)| *index == media_index)
                        .map(|(_, _, name)| name.clone());
                    let pair = event_pair_alias(conversions.get(response_index), media_index)
                        .map(str::to_owned);
                    let noun = stream.item_noun();
                    // The wrapper is named after whichever half is present, and the two agree
                    // wherever both are: each is `response_media_names` over the same status, and
                    // an event entry is in both name spaces.
                    let base = match (&validator, &pair) {
                        (Some(validator), _) => validator.trim_start_matches("validate").to_owned(),
                        (None, Some(pair)) => pair.trim_suffix(noun).to_owned(),
                        (None, None) => return None,
                    };
                    // The envelope is validated only, never converted, so it is bound exactly where the decoded data is validated.
                    let envelope = match (stream, &validator) {
                        (StreamKind::Sequence(SequenceKind::SseJson), Some(validator)) => {
                            Some(EnvelopeCheck {
                                validator: sse_envelope_name(validator),
                                function: format!("check{base}Frame"),
                            })
                        }
                        _ => None,
                    };
                    // A text-data event, and a part whose slot cannot arrive as JSON (`part_may_decode_json`), is never parsed, so it has no lossless value to hand the check.
                    let parsed = match &response.media[media_index].multipart {
                        Some(MultipartResponsePlan::Stream { slot, .. }) => {
                            part_may_decode_json(&slot.shape)
                        }
                        _ => !matches!(stream, StreamKind::Sequence(SequenceKind::SseText { .. })),
                    };
                    let lossless = pair.is_some()
                        && parsed
                        && model
                            .transform_facts()
                            .reaches_kind(schema, TransformKind::IntegerBigInt);
                    Some(EventCheck {
                        response_index,
                        media_index,
                        function: format!("check{base}{noun}"),
                        validator,
                        pair,
                        envelope,
                        lossless,
                    })
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

enum InputMember<'a> {
    Parameter {
        location: ParamLocation,
        name: &'a str,
    },
    Querystring,
    Body,
}

/// The accessor for one nested input member, reused by both the presence guard and validator call.
///
/// `root` is the object the request actually dispatches: the caller's own input, or — where the
/// request converts — the encoded one, so a validator observes wire values and never an application
/// `Date`.
fn input_member(member: InputMember<'_>, root: &str) -> String {
    match member {
        InputMember::Parameter { location, name } => {
            // `location` is always one of the four fixed identifiers (path/query/header/cookie), so
            // it is always dot-accessed; only a non-identifier parameter name needs a bracket key.
            let location = super::parameter_group_name(location.into());
            let key = render_property_key(name);
            if key == name {
                format!("{root}.{location}?.{name}")
            } else {
                format!("{root}.{location}?.[{key}]")
            }
        }
        InputMember::Querystring => format!(
            "{root}.{}",
            super::parameter_group_name(ParameterGroup::Querystring)
        ),
        InputMember::Body => format!("{root}.body"),
    }
}

/// Where one operation's validator imports resolve from and to: the module doing the importing, and
/// the bound engine's artifact directory, file and extension it imports out of. Grouped because the
/// four travel together and mean nothing apart.
struct ValidatorModule<'a> {
    from_file: &'a str,
    artifact: &'a str,
    file_base: &'a str,
    extension: &'a str,
}

/// The `Issue` type import plus the per-operation checks pulled from the bound engine's artifact.
fn write_validator_imports(
    output: &mut String,
    request: &[RequestCheck],
    response: &[ResponseCheck],
    events: &[EventCheck],
    module: &ValidatorModule<'_>,
) {
    let ValidatorModule {
        from_file,
        artifact,
        file_base,
        extension,
    } = *module;
    output.push_str("import type { Issue } from ");
    output.push_str(&render_ts_string(&relative_import(
        from_file,
        &[artifact, "runtime"],
        extension,
    )));
    output.push_str(";\n");
    let validators = request
        .iter()
        .map(|check| check.validator.as_str())
        .chain(
            response
                .iter()
                .flat_map(|check| check.body.iter().map(|body| body.validator.as_str())),
        )
        .chain(
            response
                .iter()
                .filter_map(|check| check.headers_validator.as_deref()),
        )
        .chain(events.iter().filter_map(|check| check.validator.as_deref()))
        .chain(
            events
                .iter()
                .filter_map(|check| check.envelope.as_ref())
                .map(|envelope| envelope.validator.as_str()),
        )
        .collect::<BTreeSet<_>>();
    output.push_str("import { ");
    output.push_str(&validators.into_iter().collect::<Vec<_>>().join(", "));
    output.push_str(" } from ");
    output.push_str(&render_ts_string(&relative_import(
        from_file,
        &[artifact, "operations", file_base],
        extension,
    )));
    output.push_str(";\n");
}

/// The result-returning function body: today's single `execute` call when nothing is bound, else a
/// pre-dispatch request check and a post-dispatch response check around it.
fn result_function_body(
    stem: &str,
    request: &[RequestCheck],
    response: &[ResponseCheck],
    encodes_request: bool,
    dispatched: &str,
    transforms: &[ResponseTransform],
) -> String {
    if request.is_empty() && response.is_empty() && transforms.is_empty() && !encodes_request {
        return format!("  return execute<{stem}Result>(transport, descriptor, input, args[0]);\n");
    }
    // With a response conversion bound, `execute` hands back the pre-conversion surface and each
    // converting branch is narrowed and converted before it is returned; the branches that convert
    // nothing are the same declaration on both surfaces and fall through untouched.
    let executed = if transforms.is_empty() {
        format!("{stem}Result")
    } else {
        format!("{stem}ResultWire")
    };
    let mut body = String::new();
    if encodes_request {
        body.push_str(&format!("  let wire: {stem}InputWire;\n"));
        body.push_str("  try {\n");
        body.push_str(&format!("    wire = encode{stem}Input(input);\n"));
        body.push_str("  } catch (error) {\n");
        body.push_str("    if (error instanceof TransformError) {\n");
        body.push_str("      return { outcome: \"request-transform\", ok: false, error };\n");
        body.push_str("    }\n");
        body.push_str("    throw error;\n");
        body.push_str("  }\n");
    }
    if !request.is_empty() {
        body.push_str("  const requestIssues: Issue[] = [];\n");
        // Consecutive checks sharing a scope share its block.
        for group in request.chunk_by(|left, right| left.scope == right.scope) {
            match group.first().and_then(|check| check.scope.as_deref()) {
                Some(scope) => {
                    body.push_str(&format!("  if ({scope}) {{\n"));
                    for check in group {
                        write_request_check(&mut body, check, "    ");
                    }
                    body.push_str("  }\n");
                }
                None => {
                    for check in group {
                        write_request_check(&mut body, check, "  ");
                    }
                }
            }
        }
        body.push_str("  if (requestIssues.length > 0) {\n");
        body.push_str(
            "    return { outcome: \"request-validation\", ok: false, issues: requestIssues };\n",
        );
        body.push_str("  }\n");
    }
    if response.is_empty() && transforms.is_empty() {
        body.push_str(&format!(
            "  return execute<{executed}>(transport, descriptor, {dispatched}, args[0]);\n"
        ));
        return body;
    }
    body.push_str(&format!(
        "  const result = await execute<{executed}>(transport, descriptor, {dispatched}, args[0]);\n"
    ));
    if !response.is_empty() {
        write_response_validation(&mut body, response);
    }
    // Conversion runs after validation, on every branch that declares one, so a validator only ever
    // observes wire values and a decode that rejects is reported as its own arm rather than folded
    // into a validation failure.
    for transform in transforms {
        write_response_transform(&mut body, transform);
    }
    body.push_str("  return result;\n");
    body
}

/// Writes one request check at `indent`: its loop over the elements past a positional prefix, or its guard, then the call.
fn write_request_check(body: &mut String, check: &RequestCheck, indent: &str) {
    let call = format!(
        "{}({}, {}, requestIssues);",
        check.validator, check.access, check.base_path
    );
    if let Some(each) = &check.each {
        if let Some(declaration) = &each.declaration {
            body.push_str(&format!("{indent}{declaration}\n"));
        }
        body.push_str(&format!(
            "{indent}for (const [index, item] of {}.entries()) {{\n",
            each.elements
        ));
        if let Some(upload) = &check.upload {
            body.push_str(&format!(
                "{indent}  if (!{upload}) {{\n{indent}    {call}\n{indent}  }}\n"
            ));
        } else {
            body.push_str(&format!("{indent}  {call}\n"));
        }
        body.push_str(&format!("{indent}}}\n"));
        return;
    }
    // An optional body is tested for `null` as well as absence, since the parts are read through it; any other guarded value is tested for absence alone, as the transport tests what it serializes.
    let present = check.presence.as_ref().map_or_else(
        || format!("{} !== undefined", check.access),
        |presence| format!("{presence} != null"),
    );
    let condition = match (check.guarded, &check.upload) {
        (true, Some(upload)) => Some(format!("{present} && !{upload}")),
        (true, None) => Some(present),
        (false, Some(upload)) => Some(format!("!{upload}")),
        (false, None) => None,
    };
    if let Some(condition) = condition {
        body.push_str(&format!(
            "{indent}if ({condition}) {{\n{indent}  {call}\n{indent}}}\n"
        ));
    } else {
        body.push_str(&format!("{indent}{call}\n"));
    }
}

/// One converting response branch: narrowed, converted, and returned — or reported as a
/// `response-transform` failure. The narrowing holds inside `catch` because `result` is `const` and
/// nothing in `try` assigns it, which is what lets the failure arm read `status` and `meta`.
fn write_response_transform(body: &mut String, transform: &ResponseTransform) {
    let ResponseTransform {
        outcome,
        content_type,
        decoder,
        ..
    } = transform;
    // The discriminant narrows `result` to the one arm this codec was built for, so both the value
    // it reads and the value it returns are that entry's own payload type rather than the branch's
    // union of them.
    let narrowed = match content_type {
        Some(media) => format!(
            "result.outcome === {outcome} && result.contentType === {}",
            render_ts_string(media)
        ),
        None => format!("result.outcome === {outcome}"),
    };
    body.push_str(&format!("  if ({narrowed}) {{\n"));
    body.push_str("    try {\n");
    match transform.body {
        ResponseBody::Data => {
            body.push_str(&format!(
                "      return {{ ...result, data: {decoder}(result.data) }};\n"
            ));
        }
        ResponseBody::Error => {
            body.push_str(&format!(
                "      return {{ ...result, error: {decoder}(result.error) }};\n"
            ));
        }
        ResponseBody::Both => {
            body.push_str("      return result.ok\n");
            body.push_str(&format!(
                "        ? {{ ...result, data: {decoder}(result.data) }}\n"
            ));
            body.push_str(&format!(
                "        : {{ ...result, error: {decoder}(result.error) }};\n"
            ));
        }
    }
    body.push_str("    } catch (error) {\n");
    body.push_str("      if (error instanceof TransformError) {\n");
    body.push_str("        return { outcome: \"response-transform\", ok: false, match: result.outcome, status: result.status, error, meta: result.meta };\n");
    body.push_str("      }\n");
    body.push_str("      throw error;\n");
    body.push_str("    }\n");
    body.push_str("  }\n");
}

fn write_response_validation(body: &mut String, response: &[ResponseCheck]) {
    // The outer guard admits exactly the branches that carry a check, which is what narrows
    // `result` to the arms with a `status` and a `meta` for the failure return below. A single
    // checked branch needs no inner test — the guard already established it.
    body.push_str("  if (");
    body.push_str(
        &response
            .iter()
            .map(|check| format!("result.outcome === {}", check.outcome))
            .collect::<Vec<_>>()
            .join(" || "),
    );
    body.push_str(") {\n");
    body.push_str("    const responseIssues: Issue[] = [];\n");
    let branched = response.len() > 1;
    let indent = if branched { "      " } else { "    " };
    for (index, check) in response.iter().enumerate() {
        if branched {
            let keyword = if index == 0 {
                "    if"
            } else {
                "    } else if"
            };
            body.push_str(&format!(
                "{keyword} (result.outcome === {}) {{\n",
                check.outcome
            ));
        }
        for (media_index, media_check) in check.body.iter().enumerate() {
            // A content-type-discriminated branch gates each call on the entry that was actually
            // selected, so the schema that runs is the one that entry declared.
            let indent = match &media_check.content_type {
                Some(content_type) => {
                    let keyword = if media_index == 0 { "if" } else { "} else if" };
                    body.push_str(&format!(
                        "{indent}{keyword} (result.contentType === {}) {{\n",
                        render_ts_string(content_type)
                    ));
                    &format!("{indent}  ")
                }
                None => indent,
            };
            write_body_validator_call(body, indent, media_check);
        }
        if check
            .body
            .last()
            .is_some_and(|media_check| media_check.content_type.is_some())
        {
            body.push_str(&format!("{indent}}}\n"));
        }
        if let Some(headers_validator) = &check.headers_validator {
            body.push_str(&format!(
                "{indent}{headers_validator}(result.meta.headers, [], responseIssues);\n"
            ));
        }
    }
    if branched {
        body.push_str("    }\n");
    }
    body.push_str("    if (responseIssues.length > 0) {\n");
    body.push_str("      return { outcome: \"response-validation\", ok: false, match: result.outcome, status: result.status, issues: responseIssues, meta: result.meta };\n");
    body.push_str("    }\n");
    body.push_str("  }\n");
}

/// One validator call, selecting `result.data` or `result.error` by the branch's side — or both,
/// chosen at runtime on `result.ok`, for a `default` branch that spans them.
/// The per-event pipeline the runtime calls once per yielded event: validate, then convert.
///
/// A failure throws rather than returning one, because by the time an event is decoded the result
/// has already resolved and there is no arm left to report into — the runtime catches the throw and
/// surfaces it as the stream's `StreamFailure`, with the issue list as its cause.
///
/// The order is contractual and this is where it is fixed: a validator describes the wire value, so
/// it runs before the codec replaces that value with its application form. Where nothing converts,
/// the value is returned unchanged — validation is assert-only, so the event the consumer receives
/// is the one that was checked.
///
/// The parameter names the event's wire type wherever this converts, because that is what the codec
/// accepts; the runtime's own `unknown` meets it at the descriptor's hook slot, which is declared
/// for exactly that.
///
/// A check whose pair reaches an int64 (`EventCheck::lossless`) also takes the item's lossless value, which the runtime parses with the descriptor's reviver, and revives the exact int64 tokens into the item before it validates and decodes it.
/// The hook of one JSON part of a multipart response decoded by name or by position (`ResponsePartCodec`): it revives the part's exact int64 tokens from the lossless value the runtime parsed with the descriptor's reviver, then decodes what that returns.
fn write_part_check(output: &mut String, codec: &ResponsePartCodec<'_>) {
    let name = &codec.name;
    output.push_str(&format!(
        "function {}(data: {name}Wire, lossless: unknown): unknown {{\n",
        codec.check()
    ));
    output.push_str(&format!(
        "  return decode{name}(revive{name}(data, lossless));\n"
    ));
    output.push_str("}\n");
}

fn write_event_check(output: &mut String, check: &EventCheck) {
    let EventCheck {
        validator,
        pair,
        function,
        lossless,
        ..
    } = check;
    let parameter = match pair {
        Some(pair) => format!("{pair}Wire"),
        None => "unknown".to_owned(),
    };
    let revived = match pair {
        Some(pair) if *lossless => {
            output.push_str(&format!(
                "function {function}(data: {parameter}, lossless: unknown): unknown {{\n"
            ));
            output.push_str(&format!(
                "  const revived = revive{pair}(data, lossless);\n"
            ));
            "revived"
        }
        _ => {
            output.push_str(&format!(
                "function {function}(data: {parameter}): unknown {{\n"
            ));
            "data"
        }
    };
    if let Some(validator) = validator {
        output.push_str("  const eventIssues: Issue[] = [];\n");
        output.push_str(&format!("  {validator}({revived}, [], eventIssues);\n"));
        output.push_str("  if (eventIssues.length > 0) {\n");
        output.push_str("    throw eventIssues;\n");
        output.push_str("  }\n");
    }
    match pair {
        Some(pair) => output.push_str(&format!("  return decode{pair}({revived});\n")),
        None => output.push_str("  return data;\n"),
    }
    output.push_str("}\n");
}

/// The check of each framed OpenAPI 3.2 JSON-data event, its `data` still the field text, against the event schema. The runtime runs it before decoding `data` and ignores what it returns, so it only throws.
fn write_envelope_check(output: &mut String, envelope: &EnvelopeCheck) {
    let EnvelopeCheck {
        validator,
        function,
    } = envelope;
    output.push_str(&format!("function {function}(event: unknown): void {{\n"));
    output.push_str("  const frameIssues: Issue[] = [];\n");
    output.push_str(&format!("  {validator}(event, [], frameIssues);\n"));
    output.push_str("  if (frameIssues.length > 0) {\n");
    output.push_str("    throw frameIssues;\n");
    output.push_str("  }\n");
    output.push_str("}\n");
}

fn write_body_validator_call(body: &mut String, indent: &str, check: &BodyCheck) {
    let validator = &check.validator;
    match check.body {
        ResponseBody::Data => {
            body.push_str(&format!(
                "{indent}{validator}(result.data, [], responseIssues);\n"
            ));
        }
        ResponseBody::Error => {
            body.push_str(&format!(
                "{indent}{validator}(result.error, [], responseIssues);\n"
            ));
        }
        ResponseBody::Both => {
            body.push_str(&format!("{indent}if (result.ok) {{\n"));
            body.push_str(&format!(
                "{indent}  {validator}(result.data, [], responseIssues);\n"
            ));
            body.push_str(&format!("{indent}}} else {{\n"));
            body.push_str(&format!(
                "{indent}  {validator}(result.error, [], responseIssues);\n"
            ));
            body.push_str(&format!("{indent}}}\n"));
        }
    }
}

/// The orThrow function body: today's direct `executeOrThrow` when nothing is bound, else `unwrap`
/// over the validated base function so request and response checks apply before the throw.
fn throw_function_body(name: &str, stem: &str, binding: bool) -> String {
    if binding {
        format!("  return unwrap(await {name}(transport, input, ...args));\n")
    } else {
        format!("  return executeOrThrow<{stem}Result>(transport, descriptor, input, args[0]);\n")
    }
}

/// Names a client operation module binds without getting them from the types artifact: the runtime
/// kernel identifiers it imports, and the TypeScript globals its own signatures name in type
/// position. A component import carrying one of these collides with the binding — a duplicate
/// identifier for the kernel names, and for a global the built-in silently stops resolving, so
/// `Promise<Result>` against a document that declares a component named `Promise` is `TS2315: Type
/// 'Promise' is not generic`.
///
/// Reserved unconditionally, for the same reason `Req` and `Missing` are: which kernel imports a
/// module ends up writing depends on its resolved auth, parameter and validation shape, none of
/// which is settled when the import block is built. Reserving the union costs an alias only when a
/// component actually carries one of these names.
///
/// Only the globals emitted client code *names* belong here. `Readonly`, `Set`, `Omit` and the rest
/// appear solely in the embedded runtime assets under `runtime/`, which never hold a user schema
/// and so cannot be shadowed; `no_builtin_generics_in_schema_bearing_modules` is what keeps that
/// true as the emitters change.
const CLIENT_MODULE_BINDINGS: &[&str] = &[
    // runtime/result
    "RequestPhaseFailure",
    "ResponseMeta",
    "ResponsePhaseFailure",
    "UnknownHttpError",
    "unwrap",
    // runtime/transport
    "AmbientClientCertificate",
    "AmbientCookieCredential",
    "BasicCredential",
    "CallOptions",
    "OperationDescriptor",
    "Transport",
    "authAlternatives",
    "basicCredential",
    "bearerCredential",
    "binaryBody",
    "cookieKeyCredential",
    "discriminatedBody",
    "execute",
    "executeOrThrow",
    "headerKeyCredential",
    "httpSchemeCredential",
    "iterableBody",
    "jsonBody",
    "jsonQuerystring",
    "multipartBody",
    "multipartStreamBody",
    "mutualTlsCredential",
    "optionalBody",
    "positionalMultipartBody",
    "positionalPartValues",
    "queryKeyCredential",
    "selectsUploadMedia",
    "serializedQuerystring",
    "textBody",
    "textQuerystring",
    "urlencodedBody",
    "urlencodedQuerystring",
    // client/transform/runtime
    LOSSLESS_INT64_REVIVER,
    // runtime/serialize
    "decodeJsonSequence",
    "decodeMultipartResponse",
    "decodeMultipartStream",
    "decodePositionalMultipartResponse",
    "encodeJsonLines",
    "encodeJsonSeq",
    "encodeMultipartStream",
    "encodeSseEvents",
    "encodeSseTextEvents",
    // validators/runtime
    "Issue",
    // types/headers
    "TypedHeaders",
    // TypeScript globals named by the emitted operation signatures.
    "Promise",
];

/// Every name a client operation module declares or imports from the types artifact. A component
/// import carrying one of these would be shadowed by the local declaration or duplicate the
/// operation-type import, so `assign_import_aliases` renames it. `Req` and `Missing` are reserved
/// unconditionally: they are the call-args helpers, and which of them this operation declares
/// depends on its resolved auth shape, which is not settled when imports are written.
fn client_declarations(
    stem: &str,
    operation_type_names: &BTreeSet<String>,
    transforming: bool,
    conversions: &[ResponseConversion],
    slot_codecs: &[SlotCodec<'_>],
    part_codecs: &[ResponsePartCodec<'_>],
) -> BTreeSet<String> {
    let mut declared = BTreeSet::from([
        format!("{stem}Input"),
        format!("{stem}Result"),
        format!("{stem}CallArgs"),
        "descriptor".to_owned(),
        "Req".to_owned(),
        "Missing".to_owned(),
    ]);
    // The pre-conversion surfaces are reserved for the whole compile rather than per operation:
    // which operations declare one is not settled when the declaration set is built, but a
    // representation that converts nothing can produce none of them, and reserving three names
    // per operation there would cost three allocations for nothing.
    if transforming {
        declared.extend([
            format!("{stem}ResultWire"),
            format!("{stem}InputWire"),
            format!("{stem}RequestWire"),
        ]);
    }
    // The per-entry payload pairs are declarations of this module too, so a component whose type
    // name equals one of them has to be aliased rather than shadow it.
    for conversion in conversions {
        if let ResponseConversion::PerEntry(entries) = conversion {
            for entry in entries {
                declared.insert(format!("{}Wire", entry.name));
                declared.insert(entry.name.clone());
            }
        }
    }
    for name in slot_codecs
        .iter()
        .map(|codec| &codec.name)
        .chain(part_codecs.iter().map(|codec| &codec.name))
    {
        declared.insert(format!("{name}Wire"));
        declared.insert(name.clone());
    }
    declared.extend(operation_type_names.iter().cloned());
    declared
}

/// `CLIENT_MODULE_BINDINGS` plus every parameter-serializer helper name, interned once for the
/// process. Borrowed by `assign_import_aliases` rather than folded into the per-module declaration
/// set: it is the same 36 constant names for every emitted operation module, and owning them there
/// would allocate once per module for nothing.
fn client_module_bindings() -> &'static BTreeSet<&'static str> {
    static BINDINGS: OnceLock<BTreeSet<&'static str>> = OnceLock::new();
    BINDINGS.get_or_init(|| {
        CLIENT_MODULE_BINDINGS
            .iter()
            .copied()
            .chain(HelperId::ALL.into_iter().map(helper_export_name))
            .collect()
    })
}

fn write_component_imports(
    output: &mut String,
    imports: BTreeMap<String, BTreeSet<String>>,
    aliases: &HashMap<String, String>,
    extension: &str,
    from_file: &str,
    types_dir: &str,
) {
    for (file, names) in imports {
        output.push_str("import type { ");
        output.push_str(
            &names
                .into_iter()
                .map(|name| import_clause(name, aliases))
                .collect::<Vec<_>>()
                .join(", "),
        );
        output.push_str(" } from ");
        output.push_str(&render_ts_string(&relative_import(
            from_file,
            &[types_dir, "components", &file],
            extension,
        )));
        output.push_str(";\n");
    }
}

fn operation_type_imports(
    plan: &OperationPlan,
    stem: &str,
    conversions: &[ResponseConversion],
) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    if plan.body_plan.as_ref().is_some_and(body_uses_json_alias) {
        names.insert(format!("{stem}Request"));
    }
    for (index, response) in plan.response_table.iter().enumerate() {
        // A branch that renders its payload inline has no reader for the status-wide alias, so
        // importing it would be an unused import.
        if matches!(response.payload, PayloadDisposition::Payload)
            && !renders_payload_inline(response)
        {
            names.insert(response_type_name(stem, response));
            // Only a status-wide conversion reads the status-wide twin; a per-entry one declares
            // its own pairs in this module and imports neither.
            if matches!(conversions.get(index), Some(ResponseConversion::Whole(_))) {
                names.insert(format!("{}Wire", response_type_name(stem, response)));
            }
        }
        if response.has_headers {
            names.insert(format!("{}Headers", response_type_name(stem, response)));
        }
    }
    names
}

fn body_uses_json_alias(plan: &BodyPlan) -> bool {
    match plan {
        BodyPlan::Json { .. } => true,
        BodyPlan::ContentTypeDiscriminated { .. } => json_body_count(plan) == 1,
        BodyPlan::TopLevelText { .. }
        | BodyPlan::TopLevelBinary { .. }
        | BodyPlan::TopLevelStream { .. }
        | BodyPlan::Sequence { .. }
        | BodyPlan::FormUrlencoded { .. }
        | BodyPlan::Multipart { .. }
        | BodyPlan::PositionalMultipart { .. }
        | BodyPlan::MultipartSequence { .. } => false,
    }
}

/// The component types a querystring's input member names: its planned fields' for a form value, its schema's for a typed one, and none for the caller's pre-serialized string.
fn collect_querystring_imports(
    renderer: &TypesEmitter<'_, '_>,
    plan: &QuerystringPlan,
    axis: TypeAxis,
    imports: &mut BTreeMap<String, BTreeSet<String>>,
) {
    match &plan.encoding {
        QuerystringEncoding::FormUrlencoded { fields } => {
            collect_form_field_imports(renderer, PartSender::Client, fields, axis, imports);
        }
        QuerystringEncoding::Json | QuerystringEncoding::Text => {
            renderer.collect_operation_imports(&plan.schema, TypePosition::Request, axis, imports);
        }
        QuerystringEncoding::CallerSerialized => {}
    }
}

fn collect_form_field_imports(
    renderer: &TypesEmitter<'_, '_>,
    sender: PartSender,
    fields: &[FormFieldPlan],
    axis: TypeAxis,
    imports: &mut BTreeMap<String, BTreeSet<String>>,
) {
    for field in fields {
        if let Some(schema) = form_field_render_schema(renderer.model, field).schema {
            renderer.collect_operation_imports(schema, sender.position(), axis, imports);
        }
        // A nested part renders its own parts, so only their values name components.
        match field.nested.as_ref() {
            Some(NestedPartsPlan::Named(fields)) => {
                collect_form_field_imports(renderer, sender, fields, axis, imports);
            }
            Some(NestedPartsPlan::Positional(parts)) => {
                collect_positional_part_imports(renderer, sender, parts, axis, imports);
            }
            None => {}
        }
    }
}

fn collect_positional_part_imports(
    renderer: &TypesEmitter<'_, '_>,
    sender: PartSender,
    parts: &PositionalPartsPlan,
    axis: TypeAxis,
    imports: &mut BTreeMap<String, BTreeSet<String>>,
) {
    for part in parts.prefix.iter().chain(&parts.rest) {
        collect_positional_part_import(renderer, sender, part, axis, imports);
    }
}

pub(super) fn collect_positional_part_import(
    renderer: &TypesEmitter<'_, '_>,
    sender: PartSender,
    part: &PositionalPartPlan,
    axis: TypeAxis,
    imports: &mut BTreeMap<String, BTreeSet<String>>,
) {
    collect_form_field_imports(
        renderer,
        sender,
        std::slice::from_ref(&part.value),
        axis,
        imports,
    );
    for header in &part.headers {
        renderer.collect_operation_imports(
            &header.schema,
            sender.position(),
            part_header_axis(renderer.model, &header.schema),
            imports,
        );
    }
}

/// The surface a header value written with `String()` takes, a part header's or an MSW handler's schema-style response header's. No codec runs on such a header: `String()` writes a bigint's digits exactly, so an int64 header takes its application type, as every other text position does.
/// A date/time transform would make that type an object the encoder refuses, so a header reaching one keeps its wire type.
pub(super) fn part_header_axis(model: &EmissionModel<'_>, schema: &SchemaNode) -> TypeAxis {
    if reaches_non_integer_transform(model, schema) {
        TypeAxis::Wire
    } else {
        TypeAxis::Application
    }
}

fn collect_body_imports(
    renderer: &TypesEmitter<'_, '_>,
    plan: &BodyPlan,
    axis: TypeAxis,
    imports: &mut BTreeMap<String, BTreeSet<String>>,
) {
    match plan {
        BodyPlan::FormUrlencoded { fields, .. } | BodyPlan::Multipart { fields, .. } => {
            collect_form_field_imports(renderer, PartSender::Client, fields, axis, imports);
        }
        BodyPlan::ContentTypeDiscriminated { arms, .. } => {
            let inline_json = json_body_count(plan) > 1;
            for arm in arms {
                collect_discriminated_body_imports(renderer, &arm.plan, axis, inline_json, imports);
            }
        }
        // The items of an OpenAPI 3.2 sequential body render on the same axis on either axis of the input: the application axis where their own codec converts them, and otherwise the wire axis, because no conversion runs on them.
        BodyPlan::TopLevelStream {
            items: Some(items), ..
        }
        | BodyPlan::Sequence { items, .. } => {
            renderer.collect_operation_imports(
                &items.schema,
                TypePosition::Request,
                request_items_axis(renderer.model, items.kind, &items.schema),
                imports,
            );
        }
        BodyPlan::PositionalMultipart { parts, .. } => {
            collect_positional_part_imports(renderer, PartSender::Client, parts, axis, imports);
        }
        BodyPlan::MultipartSequence { part, .. } => {
            collect_positional_part_import(renderer, PartSender::Client, part, axis, imports);
        }
        BodyPlan::Json { .. }
        | BodyPlan::TopLevelText { .. }
        | BodyPlan::TopLevelBinary { .. }
        | BodyPlan::TopLevelStream { items: None, .. } => {}
    }
}

/// Visits how every OpenAPI 3.2 sequential arm of a body frames its items, a discriminated body's arms included: a stream of multipart parts as `SequenceKind::Multipart`.
fn for_each_stream_kind(plan: &BodyPlan, visit: &mut impl FnMut(SequenceKind)) {
    match plan {
        BodyPlan::TopLevelStream {
            items: Some(items), ..
        }
        | BodyPlan::Sequence { items, .. } => visit(items.kind),
        BodyPlan::MultipartSequence { .. } => visit(SequenceKind::Multipart),
        BodyPlan::ContentTypeDiscriminated { arms, .. } => {
            for arm in arms {
                for_each_stream_kind(&arm.plan, visit);
            }
        }
        BodyPlan::Json { .. }
        | BodyPlan::TopLevelText { .. }
        | BodyPlan::TopLevelBinary { .. }
        | BodyPlan::TopLevelStream { items: None, .. }
        | BodyPlan::FormUrlencoded { .. }
        | BodyPlan::Multipart { .. }
        | BodyPlan::PositionalMultipart { .. } => {}
    }
}

fn collect_discriminated_body_imports(
    renderer: &TypesEmitter<'_, '_>,
    plan: &BodyPlan,
    axis: TypeAxis,
    inline_json: bool,
    imports: &mut BTreeMap<String, BTreeSet<String>>,
) {
    if let BodyPlan::Json {
        schema: Some(schema),
        ..
    } = plan
        && inline_json
    {
        renderer.collect_operation_imports(schema, TypePosition::Request, axis, imports);
        return;
    }
    collect_body_imports(renderer, plan, axis, imports);
}

fn json_body_count(plan: &BodyPlan) -> usize {
    match plan {
        BodyPlan::Json { .. } => 1,
        BodyPlan::ContentTypeDiscriminated { arms, .. } => {
            arms.iter().map(|arm| json_body_count(&arm.plan)).sum()
        }
        BodyPlan::TopLevelText { .. }
        | BodyPlan::TopLevelBinary { .. }
        | BodyPlan::TopLevelStream { .. }
        | BodyPlan::Sequence { .. }
        | BodyPlan::FormUrlencoded { .. }
        | BodyPlan::Multipart { .. }
        | BodyPlan::PositionalMultipart { .. }
        | BodyPlan::MultipartSequence { .. } => 0,
    }
}

/// The caller-facing input object, on either surface. The wire surface is what the request
/// conversion produces and what `execute` then serializes; a position reaching no transform renders
/// the same declaration on both, which is why only converting operations declare the second one.
fn render_input(
    renderer: &TypesEmitter<'_, '_>,
    operation: &Operation,
    plan: &OperationPlan,
    stem: &str,
    documentation: &DocumentationConfig,
    axis: TypeAxis,
    request_twin: bool,
) -> String {
    if plan.param_plans.is_empty() && plan.querystring_plan.is_none() && plan.body_plan.is_none() {
        return "{}".to_owned();
    }
    let parameters = planned_parameters(operation, plan);
    let mut output = String::from("{\n");
    for group_key in super::PARAMETER_GROUPS {
        let ParameterGroup::Location(location) = group_key else {
            if let (Some(querystring), Some(parameter)) =
                (&plan.querystring_plan, &operation.querystring)
            {
                write_querystring_input(
                    &mut output,
                    renderer,
                    parameter,
                    querystring,
                    documentation,
                    axis,
                );
            }
            continue;
        };
        let group = parameters
            .iter()
            .filter(|(_, parameter, _)| parameter.location == location)
            .collect::<Vec<_>>();
        if group.is_empty() {
            continue;
        }
        output.push_str("  ");
        // Shared with the types artifact's `Request`, with the descriptor's `location` literal,
        // and with the input-member access, because all four name the same property.
        output.push_str(super::parameter_group_name(group_key));
        if !group.iter().any(|(_, parameter, _)| parameter.required) {
            output.push('?');
        }
        output.push_str(": {\n");
        for (_, parameter, parameter_plan) in group {
            if let Some(description) = &parameter.description {
                write_parameter_property_tsdoc(&mut output, description, documentation, 4);
            }
            output.push_str("    ");
            output.push_str(&render_property_key(&parameter_plan.name));
            if !parameter.required {
                output.push('?');
            }
            output.push_str(": ");
            if parameter_plan.caller_serialized {
                // The client cannot serialize this media type, so the input is the caller's
                // pre-serialized wire string rather than the declared schema (OASTS5006).
                output.push_str("string");
            } else {
                let parameter_axis = if axis == TypeAxis::Wire
                    && !parameter_transforms(renderer.model, parameter_plan)
                {
                    TypeAxis::Application
                } else {
                    axis
                };
                output.push_str(&renderer.render_type(
                    &parameter_plan.schema,
                    TypePosition::Request,
                    parameter_axis,
                    4,
                ));
            }
            output.push_str(";\n");
        }
        output.push_str("  };\n");
    }
    if let Some(body_plan) = &plan.body_plan {
        output.push_str("  body");
        if !operation
            .request_body
            .as_ref()
            .is_some_and(|body| body.required)
        {
            output.push('?');
        }
        output.push_str(": ");
        output.push_str(&render_body_input(
            renderer,
            body_plan,
            stem,
            2,
            axis,
            request_twin,
        ));
        output.push_str(";\n");
    }
    output.push('}');
    output
}

/// The `querystring` input member. A form-urlencoded value renders its planned fields, as a urlencoded body's input does, because those fields are what the descriptor serializes.
fn write_querystring_input(
    output: &mut String,
    renderer: &TypesEmitter<'_, '_>,
    parameter: &QuerystringParam,
    plan: &QuerystringPlan,
    documentation: &DocumentationConfig,
    axis: TypeAxis,
) {
    if let Some(description) = &parameter.description {
        write_parameter_property_tsdoc(output, description, documentation, 2);
    }
    output.push_str("  ");
    output.push_str(super::parameter_group_name(ParameterGroup::Querystring));
    if !plan.required {
        output.push('?');
    }
    output.push_str(": ");
    let value_axis = if axis == TypeAxis::Wire && !querystring_transforms(renderer.model, plan) {
        TypeAxis::Application
    } else {
        axis
    };
    match &plan.encoding {
        QuerystringEncoding::FormUrlencoded { fields } => {
            output.push_str(&render_form_input(
                renderer,
                PartSender::Client,
                (fields, FieldFraming::Urlencoded),
                2,
                axis,
            ));
        }
        QuerystringEncoding::Json | QuerystringEncoding::Text => {
            output.push_str(&renderer.render_querystring_value(parameter, value_axis, 2));
        }
        // The client cannot serialize this media type, so the input is the caller's pre-serialized query string rather than the declared schema (OASTS5006).
        QuerystringEncoding::CallerSerialized => output.push_str("string"),
    }
    output.push_str(";\n");
}

fn planned_parameters<'operation>(
    operation: &'operation Operation,
    plan: &'operation OperationPlan,
) -> Vec<(usize, &'operation Param, &'operation ParameterPlan)> {
    plan.param_plans
        .iter()
        .map(|parameter_plan| {
            // Parameter plans are constructed by iterating this operation's parameter list and
            // preserve each source identity unchanged.
            operation
                .parameters
                .iter()
                .enumerate()
                .find(|(_, parameter)| parameter.source == parameter_plan.source)
                .map(|(index, parameter)| (index, parameter, parameter_plan))
                .expect("a client parameter plan originates from its operation")
        })
        .collect()
}

fn write_parameter_property_tsdoc(
    output: &mut String,
    description: &str,
    documentation: &DocumentationConfig,
    indent: usize,
) {
    if !documentation.enabled || !documentation.description {
        return;
    }
    push_indent(output, indent);
    output.push_str("/**\n");
    if !documentation.summary {
        push_indent(output, indent);
        output.push_str(" * @remarks\n");
    }
    for line in encode_comment_text(description).split('\n') {
        push_indent(output, indent);
        output.push_str(" * ");
        output.push_str(line);
        output.push('\n');
    }
    push_indent(output, indent);
    output.push_str(" */\n");
}

/// `body_twin` says the types artifact declared a wire twin of the request alias, which it does
/// only where the request converts — so a wire-axis render for a request that converts nothing
/// still names the application alias, the only one that exists.
fn render_body_input(
    renderer: &TypesEmitter<'_, '_>,
    plan: &BodyPlan,
    stem: &str,
    indent: usize,
    axis: TypeAxis,
    body_twin: bool,
) -> String {
    match plan {
        BodyPlan::Json { .. } => {
            if axis == TypeAxis::Wire && body_twin {
                format!("{stem}RequestWire[\"body\"]")
            } else {
                format!("{stem}Request[\"body\"]")
            }
        }
        BodyPlan::TopLevelText { .. } => "string".to_owned(),
        BodyPlan::TopLevelBinary { .. } => "Uint8Array".to_owned(),
        BodyPlan::PositionalMultipart { parts, .. } => {
            render_positional_input(renderer, PartSender::Client, parts, indent, axis)
        }
        // Each item is what the rest element of a body encoded by position takes; a part is read only once the stream is, so a source still producing parts is taken as it is.
        BodyPlan::MultipartSequence { part, .. } => {
            let item =
                render_positional_part_input(renderer, PartSender::Client, part, indent, axis);
            format!("AsyncIterable<{item}> | Iterable<{item}>")
        }
        BodyPlan::TopLevelStream { items: None, .. } => "ReadableStream<Uint8Array>".to_owned(),
        // The same rule the types artifact renders the body with, so the two cannot disagree.
        BodyPlan::TopLevelStream {
            items: Some(items), ..
        }
        | BodyPlan::Sequence { items, .. } => renderer.media_payload_type(
            "",
            &items.schema,
            Some(StreamKind::Sequence(items.kind)),
            TypePosition::Request,
            axis,
            indent,
        ),
        BodyPlan::FormUrlencoded { fields, .. } => render_form_input(
            renderer,
            PartSender::Client,
            (fields, FieldFraming::Urlencoded),
            indent,
            axis,
        ),
        BodyPlan::Multipart { fields, .. } => render_form_input(
            renderer,
            PartSender::Client,
            (fields, FieldFraming::ByName),
            indent,
            axis,
        ),
        BodyPlan::ContentTypeDiscriminated { arms, all_concrete } => {
            let inline_json = json_body_count(plan) > 1;
            arms.iter()
                .map(|arm| {
                    let content_type = if *all_concrete {
                        render_ts_string(&arm.media)
                    } else {
                        "string".to_owned()
                    };
                    format!(
                        "{{ contentType: {content_type}; body: {} }}",
                        render_discriminated_body_input(
                            renderer,
                            &arm.plan,
                            stem,
                            indent,
                            axis,
                            body_twin,
                            inline_json,
                        )
                    )
                })
                .collect::<Vec<_>>()
                .join(" | ")
        }
    }
}

fn render_discriminated_body_input(
    renderer: &TypesEmitter<'_, '_>,
    plan: &BodyPlan,
    stem: &str,
    indent: usize,
    axis: TypeAxis,
    body_twin: bool,
    inline_json: bool,
) -> String {
    if let BodyPlan::Json { schema, .. } = plan
        && inline_json
    {
        return schema.as_ref().map_or_else(
            || "unknown".to_owned(),
            |schema| renderer.render_type(schema, TypePosition::Request, axis, indent),
        );
    }
    render_body_input(renderer, plan, stem, indent, axis, body_twin)
}

/// The side that sends a multipart part, which decides the types its value takes: the client sends a request's parts, and an MSW handler a streamed response's.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PartSender {
    Client,
    Handler,
}

impl PartSender {
    /// Where the part's schema is rendered, which decides whether its `readOnly` or its `writeOnly` properties are left out.
    fn position(self) -> TypePosition {
        match self {
            Self::Client => TypePosition::Request,
            Self::Handler => TypePosition::Response,
        }
    }

    /// The value a byte part takes: an upload handle from the client, and the bytes themselves from a handler, as its buffered byte bodies are.
    fn upload(self) -> &'static str {
        match self {
            Self::Client => "Blob | File",
            Self::Handler => "Uint8Array",
        }
    }
}

/// The globals the client's upload type (`PartSender::upload`) names, which a module rendering an upload reserves against its component imports.
const CLIENT_UPLOAD_GLOBALS: [&str; 2] = ["Blob", "File"];

/// Whether a multipart part takes an upload (`PartSender::upload`), itself or through any part it nests: a binary upload takes one under every media, and a part whose media mix text and bytes is wrapped and takes one under each byte media.
pub(super) fn part_uploads(field: &FormFieldPlan) -> bool {
    field.is_binary_upload()
        || field.admits_upload()
        || match &field.nested {
            Some(NestedPartsPlan::Positional(parts)) => positional_parts_upload(parts),
            Some(NestedPartsPlan::Named(fields)) => fields.iter().any(part_uploads),
            None => false,
        }
}

pub(super) fn positional_parts_upload(parts: &PositionalPartsPlan) -> bool {
    parts
        .prefix
        .iter()
        .chain(&parts.rest)
        .any(|part| part_uploads(&part.value))
}

/// Whether a request body's input type names an upload (`Blob | File`) somewhere, in any arm of a body discriminated by media.
fn body_takes_upload(plan: &BodyPlan) -> bool {
    match plan {
        BodyPlan::ContentTypeDiscriminated { arms, .. } => {
            arms.iter().any(|arm| body_takes_upload(&arm.plan))
        }
        BodyPlan::FormUrlencoded { fields, .. } | BodyPlan::Multipart { fields, .. } => {
            fields.iter().any(part_uploads)
        }
        BodyPlan::PositionalMultipart { parts, .. } => positional_parts_upload(parts),
        BodyPlan::MultipartSequence { part, .. } => part_uploads(&part.value),
        BodyPlan::Json { .. }
        | BodyPlan::TopLevelText { .. }
        | BodyPlan::TopLevelBinary { .. }
        | BodyPlan::TopLevelStream { .. }
        | BodyPlan::Sequence { .. } => false,
    }
}

/// Whether a request body's input type is `Uint8Array` in some arm. A byte stream names it too, through `request_stream_globals`.
fn body_takes_bytes(plan: &BodyPlan) -> bool {
    match plan {
        BodyPlan::TopLevelBinary { .. } => true,
        BodyPlan::ContentTypeDiscriminated { arms, .. } => {
            arms.iter().any(|arm| body_takes_bytes(&arm.plan))
        }
        BodyPlan::Json { .. }
        | BodyPlan::TopLevelText { .. }
        | BodyPlan::TopLevelStream { .. }
        | BodyPlan::Sequence { .. }
        | BodyPlan::FormUrlencoded { .. }
        | BodyPlan::Multipart { .. }
        | BodyPlan::PositionalMultipart { .. }
        | BodyPlan::MultipartSequence { .. } => false,
    }
}

/// The object a form body or a nested multipart part by name takes, its fields framed by `framing`.
fn render_form_input(
    renderer: &TypesEmitter<'_, '_>,
    sender: PartSender,
    (fields, framing): (&[FormFieldPlan], FieldFraming),
    indent: usize,
    axis: TypeAxis,
) -> String {
    let mut output = String::from("{\n");
    for field in fields {
        push_indent(&mut output, indent + 2);
        output.push_str(&render_property_key(&field.name));
        if !field.required {
            output.push('?');
        }
        output.push_str(": ");
        output.push_str(&render_form_field_input(
            renderer,
            sender,
            (field, framing),
            indent + 2,
            axis,
        ));
        output.push_str(";\n");
    }
    push_indent(&mut output, indent);
    output.push('}');
    output
}

#[derive(Clone, Copy)]
pub(super) struct FormFieldRenderSchema<'a> {
    pub schema: Option<&'a SchemaNode>,
    pub repeated: bool,
}

/// The schema a form field's input declaration renders, plus whether the runtime iterates it.
///
/// A wrapper belongs to each repeated item, so its `body` renders from the array item rather than
/// the array itself. Binary uploads render an opaque handle and therefore select no schema.
/// A positional part is never repeated: it renders its own schema, an array included.
/// A nested multipart part renders its nested parts instead (`render_nested_input`), so it selects no schema either.
pub(super) fn form_field_render_schema<'a>(
    model: &'a EmissionModel<'_>,
    field: &'a FormFieldPlan,
) -> FormFieldRenderSchema<'a> {
    let array_items = match field.position {
        PartPosition::ByName => schema_array_items(model, &field.schema, &mut HashSet::new()),
        PartPosition::ByPosition => None,
    };
    let schema = if field.is_binary_upload() || field.nested.is_some() {
        None
    } else if field.wrapper.wrapped {
        Some(array_items.unwrap_or(&field.schema))
    } else {
        Some(&field.schema)
    };
    FormFieldRenderSchema {
        schema,
        repeated: array_items.is_some(),
    }
}

fn render_form_field_input(
    renderer: &TypesEmitter<'_, '_>,
    sender: PartSender,
    (field, framing): (&FormFieldPlan, FieldFraming),
    indent: usize,
    axis: TypeAxis,
) -> String {
    let field_axis = if axis == TypeAxis::Wire && !form_field_transforms(renderer.model, field) {
        TypeAxis::Application
    } else {
        axis
    };
    let rendered = form_field_render_schema(renderer.model, field);
    // The runtime iterates a repeated field before it applies the wrapper, so a wrapped field's
    // body is one array element. An unwrapped non-binary field still renders its array schema
    // directly because its serializer receives each element after the runtime performs the split.
    let body = field_value_input(renderer, sender, field, rendered.schema, field_axis, indent);
    let repeat = |body: String| {
        if rendered.repeated && (rendered.schema.is_none() || field.wrapper.wrapped) {
            format!("({body})[]")
        } else {
            body
        }
    };
    if !field.wrapper.wrapped {
        return repeat(body);
    }
    if let Some(members) =
        mixed_wrapper_members(renderer, sender, field, rendered.schema, field_axis, indent)
    {
        let members = members
            .into_iter()
            .map(|member| {
                let filename = if member.upload && field.wrapper.filename {
                    "; filename?: string"
                } else {
                    ""
                };
                format!(
                    "{{ body: {}; contentType: {}{filename} }}",
                    member.body, member.content_type
                )
            })
            .collect::<Vec<_>>();
        return repeat(members.join(" | "));
    }
    let mut output = format!("{{ body: {body}; contentType: ");
    output.push_str(&wrapper_content_type(field, framing));
    if field.wrapper.filename {
        output.push_str("; filename?: string");
    }
    output.push_str(" }");
    repeat(output)
}

/// One member of the wrapper union a part whose admitted media mix text and bytes takes: the value its media take and the `contentType` that selects them.
struct MixedWrapperMember {
    body: String,
    content_type: String,
    /// Whether the member's body is an upload handle, which a filename may accompany.
    upload: bool,
}

/// The wrapper members of an OpenAPI 3.2 part whose admitted media mix text and byte media (`FieldFraming::PerMedia`), or of a part admitting objects or arrays too whose text media take only its values with a text form (`TextArmValue::TextForm`), or `None` for any other part.
/// Its text media share one member whose body is a string, or that part's type without objects, its JSON media one whose body is the value it serializes, and each byte media takes a member of its own whose body is an upload, so the caller names the media and passes the payload it takes.
/// A member's `contentType` is the literal union of its media when every one is concrete, and any string when one is a range, as a wrapper renders a range.
fn mixed_wrapper_members(
    renderer: &TypesEmitter<'_, '_>,
    sender: PartSender,
    field: &FormFieldPlan,
    schema: Option<&SchemaNode>,
    axis: TypeAxis,
    indent: usize,
) -> Option<Vec<MixedWrapperMember>> {
    let (media, text_arms) = match &field.serialization {
        FieldSerializationPlan::Content {
            media, text_arms, ..
        } if !field.is_binary_upload()
            && (field.admits_upload() || *text_arms == TextArmValue::TextForm) =>
        {
            (media, *text_arms)
        }
        FieldSerializationPlan::Content { .. }
        | FieldSerializationPlan::Style { .. }
        | FieldSerializationPlan::ByValue { .. } => return None,
    };
    let mut groups: Vec<(PayloadKind, Vec<(usize, &str)>)> = Vec::new();
    for (index, (value, payload)) in media.values.iter().zip(&media.payloads).enumerate() {
        match groups
            .iter_mut()
            .find(|(kind, _)| *kind == *payload && *payload != PayloadKind::Binary)
        {
            Some((_, values)) => values.push((index, value)),
            None => groups.push((*payload, vec![(index, value)])),
        }
    }
    Some(
        groups
            .into_iter()
            .map(|(payload, values)| {
                let concrete = values.iter().all(|(_, value)| {
                    crate::media::canonical_encoding_content_type(value)
                        .is_ok_and(|parsed| parsed.range_kind == MediaRangeKind::Concrete)
                });
                let content_type = if concrete {
                    values
                        .iter()
                        .map(|(index, value)| caller_content_type(media, *index, value))
                        .collect::<Vec<_>>()
                        .join(" | ")
                } else if let Some(content_type) =
                    multipart_range_content_type(media, values.iter().copied())
                {
                    content_type
                } else if let (PayloadKind::Binary, [(_, value)]) = (payload, values.as_slice()) {
                    byte_range_content_type(value)
                } else {
                    "string".to_owned()
                };
                let body = match (payload, text_arms) {
                    (PayloadKind::Binary, _) => sender.upload().to_owned(),
                    (PayloadKind::Text, TextArmValue::Schema) => "string".to_owned(),
                    (PayloadKind::Text, TextArmValue::TextForm) => format!(
                        "{OBJECT_EXCLUDING_GENERIC}<{}, object>",
                        field_value_input(renderer, sender, field, schema, axis, indent)
                    ),
                    (PayloadKind::Json, _) => {
                        field_value_input(renderer, sender, field, schema, axis, indent)
                    }
                };
                MixedWrapperMember {
                    body,
                    content_type,
                    upload: payload == PayloadKind::Binary,
                }
            })
            .collect(),
    )
}

/// The `contentType` a caller names under a byte media range of a mixed part, such as `image/*`: a template literal admitting any concrete type within the range, `image/${string}`, so a type from another top-level type fails to compile.
fn byte_range_content_type(value: &str) -> String {
    let essence = media_essence(value).trim().to_ascii_lowercase();
    let top_level = essence
        .split_once('/')
        .map_or(essence.as_str(), |(ty, _)| ty);
    format!("`{}/${{string}}`", template_text(top_level))
}

/// The `contentType` a caller names among admitted media of a part when one is the `multipart/*` range, as the union of each media's own type: a concrete one as `caller_content_type` renders it, a byte range such as `image/*` as `byte_range_content_type` does, and the `multipart/*` range as `multipart/${string}; boundary=${string}`, since any multipart body it carries needs a boundary (RFC 2046 §5.1.1).
/// `None` when no media is that range, or when one is a range a template cannot narrow, such as `*/*` or `text/*`, which leaves the type any string.
fn multipart_range_content_type<'a>(
    media: &PartMediaPlan,
    values: impl Iterator<Item = (usize, &'a str)> + Clone,
) -> Option<String> {
    // A media of another type rules the range out without parsing.
    let names_range = |value: &str| {
        value
            .trim_start()
            .get(.."multipart/*".len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("multipart/*"))
    };
    if !values.clone().any(|(_, value)| names_range(value)) {
        return None;
    }
    let mut multipart_range = false;
    let mut members = Vec::new();
    for (index, value) in values {
        let parsed = crate::media::canonical_encoding_content_type(value).ok()?;
        members.push(if parsed.range_kind == MediaRangeKind::Concrete {
            caller_content_type(media, index, value)
        } else if media_essence(&parsed.full) == "multipart/*" {
            multipart_range = true;
            "`multipart/${string}; boundary=${string}`".to_owned()
        } else if binary_only_media(std::slice::from_ref(&parsed.full)) {
            byte_range_content_type(value)
        } else {
            return None;
        });
    }
    multipart_range.then(|| members.join(" | "))
}

/// The `contentType` a caller names for one concrete admitted media type of a part: the media type as a literal, or, where the caller's bytes are a multipart body oasts does not frame (`PartMediaPlan::caller_boundary`), a template literal of the media type with any declared `boundary` left out, followed by the boundary the caller's bytes use, `multipart/mixed; boundary=${string}`.
fn caller_content_type(media: &PartMediaPlan, index: usize, value: &str) -> String {
    if media.caller_boundary.get(index) != Some(&true) {
        return render_ts_string(value);
    }
    // Planning marks only a concrete `multipart/*` media type, which parses.
    let declared = crate::media::canonical_without_parameter(value, "boundary")
        .expect("a caller-boundary media type is well formed");
    format!("`{}; boundary=${{string}}`", template_text(&declared))
}

/// Text placed in a TypeScript template literal, with the characters that would end it or open a placeholder escaped.
fn template_text(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        if matches!(character, '`' | '\\' | '$') {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

/// Whether some part of a request body is typed without `null` (`PartValueType::WithoutNull`), so its module names the global `NonNullable`, which a component import of that name must not shadow.
fn body_excludes_null(plan: &BodyPlan) -> bool {
    body_has_part(plan, |field| field.value_type == PartValueType::WithoutNull)
}

/// Whether some part of a request body takes a wrapper member typed without objects (`excludes_objects`), so its module names the global `Exclude`, which a component import of that name must not shadow.
fn body_excludes_objects(plan: &BodyPlan) -> bool {
    body_has_part(plan, excludes_objects)
}

/// Whether a part's wrapper types a member selecting a text media type without objects (`TextArmValue::TextForm`).
pub(super) fn excludes_objects(field: &FormFieldPlan) -> bool {
    field.wrapper.wrapped
        && matches!(
            field.serialization,
            FieldSerializationPlan::Content {
                text_arms: TextArmValue::TextForm,
                ..
            }
        )
}

/// Whether `matches` holds for some multipart part of a request body, at any nested level.
fn body_has_part(plan: &BodyPlan, matches: fn(&FormFieldPlan) -> bool) -> bool {
    fn field_has(field: &FormFieldPlan, matches: fn(&FormFieldPlan) -> bool) -> bool {
        matches(field)
            || match &field.nested {
                Some(NestedPartsPlan::Positional(parts)) => parts_have(parts, matches),
                Some(NestedPartsPlan::Named(fields)) => {
                    fields.iter().any(|field| field_has(field, matches))
                }
                None => false,
            }
    }
    fn parts_have(parts: &PositionalPartsPlan, matches: fn(&FormFieldPlan) -> bool) -> bool {
        parts
            .prefix
            .iter()
            .chain(&parts.rest)
            .any(|part| field_has(&part.value, matches))
    }
    match plan {
        BodyPlan::PositionalMultipart { parts, .. } => parts_have(parts, matches),
        BodyPlan::MultipartSequence { part, .. } => field_has(&part.value, matches),
        BodyPlan::Multipart { fields, .. } => fields.iter().any(|field| field_has(field, matches)),
        BodyPlan::ContentTypeDiscriminated { arms, .. } => {
            arms.iter().any(|arm| body_has_part(&arm.plan, matches))
        }
        BodyPlan::Json { .. }
        | BodyPlan::TopLevelText { .. }
        | BodyPlan::TopLevelBinary { .. }
        | BodyPlan::TopLevelStream { .. }
        | BodyPlan::Sequence { .. }
        | BodyPlan::FormUrlencoded { .. } => false,
    }
}

/// Whether some multipart response part decodes to bytes, alone or as one member of a part whose media mix text and bytes (`render_multipart_part_type`), so its module names the global `Uint8Array`, which a component import of that name must not shadow.
fn responses_decode_bytes(responses: &[ResponsePlan]) -> bool {
    fn plan_decodes_bytes(plan: &MultipartResponsePlan) -> bool {
        plan.slots().into_iter().any(shape_decodes_bytes)
    }
    fn shape_decodes_bytes(shape: &MultipartResponseShape) -> bool {
        match &shape.nested {
            Some(plan) => plan_decodes_bytes(plan),
            None => {
                shape.payload == MultipartResponsePayload::Binary
                    || (shape.payload == MultipartResponsePayload::Selected && mixes_bytes(shape))
            }
        }
    }
    responses
        .iter()
        .flat_map(|response| &response.media)
        .filter_map(|media| media.multipart.as_ref())
        .any(plan_decodes_bytes)
}

/// Whether some multipart response part decodes to its schema's type without `null` (`PartDecodedType::WithoutNull`), so its module names the global `NonNullable`, which a component import of that name must not shadow.
fn responses_exclude_null(responses: &[ResponsePlan]) -> bool {
    fn plan_excludes_null(plan: &MultipartResponsePlan) -> bool {
        plan.slots().into_iter().any(shape_excludes_null)
    }
    fn shape_excludes_null(shape: &MultipartResponseShape) -> bool {
        shape.decoded == PartDecodedType::WithoutNull
            || shape.nested.as_ref().is_some_and(plan_excludes_null)
    }
    responses
        .iter()
        .flat_map(|response| &response.media)
        .filter_map(|media| media.multipart.as_ref())
        .any(plan_excludes_null)
}

/// The value one part of a form field or a positional slot takes: its schema's type, `Blob | File` for an upload, or, for a nested multipart part, the tuple or object its own parts make up.
/// A part taking a payload per media can take a string or its schema's type without `null` instead (`PartValueType`).
fn field_value_input(
    renderer: &TypesEmitter<'_, '_>,
    sender: PartSender,
    field: &FormFieldPlan,
    schema: Option<&SchemaNode>,
    axis: TypeAxis,
    indent: usize,
) -> String {
    match (field.nested.as_ref(), schema) {
        (Some(NestedPartsPlan::Positional(parts)), _) => {
            render_positional_input(renderer, sender, parts, indent, axis)
        }
        (Some(NestedPartsPlan::Named(fields)), _) => render_form_input(
            renderer,
            sender,
            (fields, FieldFraming::PerMedia),
            indent,
            axis,
        ),
        (None, Some(schema)) => {
            let rendered = || renderer.render_type(schema, sender.position(), axis, indent);
            match field.value_type {
                PartValueType::Text => "string".to_owned(),
                PartValueType::WithoutNull => format!("{NULL_EXCLUDING_GENERIC}<{}>", rendered()),
                PartValueType::Schema => rendered(),
            }
        }
        (None, None) => sender.upload().to_owned(),
    }
}

/// The `contentType` a wrapped field's caller selects: the admitted media as literals when every one is concrete, a union of each media's type when one is the `multipart/*` range of a multipart part (`multipart_range_content_type`), otherwise any string.
/// A urlencoded field's media type names how its value is written, and no boundary is sent or checked for it, so `framing` keeps the range there any string.
fn wrapper_content_type(field: &FormFieldPlan, framing: FieldFraming) -> String {
    if field.wrapper.content_type_literal {
        // Planning enables a wrapped literal content type only for content-based serialization.
        let media = field
            .serialization
            .content_media()
            .expect("a wrapped field uses content-based serialization");
        media
            .values
            .iter()
            .enumerate()
            .map(|(index, value)| caller_content_type(media, index, value))
            .collect::<Vec<_>>()
            .join(" | ")
    } else {
        field
            .serialization
            .content_media()
            .filter(|_| framing != FieldFraming::Urlencoded)
            .and_then(|media| {
                multipart_range_content_type(
                    media,
                    media.values.iter().map(String::as_str).enumerate(),
                )
            })
            .unwrap_or_else(|| "string".to_owned())
    }
}

/// The caller's array for a body encoded by position: a tuple of its prefix slots, the ones past the required count optional, then the rest slot repeated.
/// A multipart body carries at least one part (RFC 2046 §5.1.1), so where its schema requires none the first slot is required: the first prefix slot, or one rest element ahead of the repeated rest when there is no prefix.
/// The schema's `minItems` requires that many leading slots too, the optional prefix slots first and then rest elements ahead of the repeated rest, up to `MAX_FOLDED_REST_ELEMENTS` of them so the tuple stays readable; the request validators check the rest.
fn render_positional_input(
    renderer: &TypesEmitter<'_, '_>,
    sender: PartSender,
    parts: &PositionalPartsPlan,
    indent: usize,
    axis: TypeAxis,
) -> String {
    let requires_none = parts.prefix.iter().all(|part| !part.value.required);
    let mut slots = parts
        .prefix
        .iter()
        .enumerate()
        .map(|(index, part)| {
            let rendered = render_positional_part_input(renderer, sender, part, indent, axis);
            if part.value.required || (requires_none && index == 0) || index < parts.min_parts {
                rendered
            } else {
                format!("{}?", parenthesize_slot(rendered))
            }
        })
        .collect::<Vec<_>>();
    if let Some(rest) = &parts.rest {
        let rendered = render_positional_part_input(renderer, sender, rest, indent, axis);
        let repeated = format!("...{}[]", parenthesize_slot(rendered.clone()));
        let folded = parts
            .min_parts
            .saturating_sub(parts.prefix.len())
            .min(MAX_FOLDED_REST_ELEMENTS);
        let leading = if parts.prefix.is_empty() {
            folded.max(1)
        } else {
            folded
        };
        slots.extend(std::iter::repeat_n(rendered, leading));
        slots.push(repeated);
    }
    format!("[{}]", slots.join(", "))
}

/// A tuple slot type ready for a `?` or `[]` suffix, which binds tighter than `|` and `&`: a slot rendering a top-level union or intersection (a nullable or composed schema included) is parenthesized.
pub(super) fn parenthesize_slot(rendered: String) -> String {
    if renders_top_level_union(&rendered) || renders_top_level_intersection(&rendered) {
        format!("({rendered})")
    } else {
        rendered
    }
}

/// Whether `rendered` is an intersection at bracket depth zero, an ` & ` outside every `()`/`[]`/`{}` pair.
fn renders_top_level_intersection(rendered: &str) -> bool {
    let mut depth = 0usize;
    let bytes = rendered.as_bytes();
    for (index, &byte) in bytes.iter().enumerate() {
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = depth.saturating_sub(1),
            b'&' if depth == 0
                && index > 0
                && bytes[index - 1] == b' '
                && bytes.get(index + 1) == Some(&b' ') =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

/// One element of a body encoded by position: the part's value, or a `{ body }` wrapper that adds the selected `contentType` where the caller chooses the media and `headers` where the part declares headers.
/// A part of array-modelled form data is a one-member object instead, `{ name: value }` or `{ [name: string]: value }` for a caller-named part, whose value renders as a form field's does (OAS 3.2 §4.14.5.3); its member is required, because a part needs a value.
pub(super) fn render_positional_part_input(
    renderer: &TypesEmitter<'_, '_>,
    sender: PartSender,
    part: &PositionalPartPlan,
    indent: usize,
    axis: TypeAxis,
) -> String {
    let field = &part.value;
    let key = match &part.naming {
        PartNaming::Unnamed => None,
        PartNaming::Named(name) => Some(render_property_key(name)),
        PartNaming::Caller => Some("[name: string]".to_owned()),
    };
    if let Some(key) = key {
        return format!(
            "{{ {key}: {} }}",
            render_form_field_input(
                renderer,
                sender,
                (field, FieldFraming::PerMedia),
                indent,
                axis
            )
        );
    }
    let field_axis = if axis == TypeAxis::Wire && !form_field_transforms(renderer.model, field) {
        TypeAxis::Application
    } else {
        axis
    };
    let body = field_value_input(
        renderer,
        sender,
        field,
        form_field_render_schema(renderer.model, field).schema,
        field_axis,
        indent,
    );
    if !field.wrapper.wrapped && part.headers.is_empty() {
        return body;
    }
    let headers = render_part_headers_member(renderer, sender, part, indent);
    if let Some(members) = mixed_wrapper_members(
        renderer,
        sender,
        field,
        form_field_render_schema(renderer.model, field).schema,
        field_axis,
        indent,
    ) {
        return members
            .into_iter()
            .map(|member| {
                format!(
                    "{{ body: {}; contentType: {}{headers} }}",
                    member.body, member.content_type
                )
            })
            .collect::<Vec<_>>()
            .join(" | ");
    }
    let mut output = format!("{{ body: {body}");
    if field.wrapper.wrapped {
        output.push_str("; contentType: ");
        output.push_str(&wrapper_content_type(field, FieldFraming::PerMedia));
    }
    output.push_str(&headers);
    output.push_str(" }");
    output
}

/// The `; headers: { … }` member of an unnamed part's wrapper, or nothing when the part declares no header.
fn render_part_headers_member(
    renderer: &TypesEmitter<'_, '_>,
    sender: PartSender,
    part: &PositionalPartPlan,
    indent: usize,
) -> String {
    let mut output = String::new();
    if !part.headers.is_empty() {
        let headers = part
            .headers
            .iter()
            .map(|header| {
                format!(
                    "{}{}: {}",
                    render_property_key(&header.name),
                    if header.required { "" } else { "?" },
                    renderer.render_type(
                        &header.schema,
                        sender.position(),
                        part_header_axis(renderer.model, &header.schema),
                        indent
                    )
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        output.push_str("; headers: { ");
        output.push_str(&headers);
        output.push_str(" }");
    }
    output
}

/// One emitted HTTP arm of a per-operation result union. The result type, the `orThrow` envelope
/// type, and the validation binding are all built from this one list, so the three can never
/// disagree about which arms exist or what each carries.
struct ResultArm {
    /// The rendered `outcome` literal: a bare number for an exact declared status, a quoted string
    /// for a range or `default`. Number literals and string literals never overlap, which is what
    /// keeps the declared-key space disjoint from the failure-tag space by construction.
    outcome: String,
    ok: bool,
    /// The rendered `status` type: a numeric literal for an exact key, `number` for a range or
    /// `default`, whose wire status is only known at runtime.
    status: String,
    payload: String,
    content_type: Option<String>,
    headers_interface: Option<String>,
}

/// The payload pair each converting media entry declares: the type its arm carries, and the wire
/// twin the pre-conversion arm carries.
///
/// Declared here rather than in the types artifact because a discriminated entry's payload is only
/// ever named by this module's own arms and by the codec that converts between them — the same
/// reason the request surface's `{Stem}Input` pair lives here.
/// The pair each part and item codec converts between, on the application axis and the wire axis, rendered from the slot's value as the input renders it.
fn render_slot_codec_pairs(renderer: &TypesEmitter<'_, '_>, codecs: &[SlotCodec<'_>]) -> String {
    let mut output = String::new();
    for codec in codecs {
        for (declared, axis) in [
            (codec.name.clone(), TypeAxis::Application),
            (format!("{}Wire", codec.name), TypeAxis::Wire),
        ] {
            write_source_metadata(&mut output, codec.source, 0);
            output.push_str("export type ");
            output.push_str(&declared);
            output.push_str(" = ");
            output.push_str(&match codec.slot {
                // The runtime refuses a null part before its codec runs, so the application side excludes `null`, while the codec's walk over the schema returns the `null` it admits.
                CodecSlot::Part(field)
                    if axis == TypeAxis::Wire && field.value_type == PartValueType::WithoutNull =>
                {
                    renderer.render_type(&codec.schema, PartSender::Client.position(), axis, 0)
                }
                CodecSlot::Part(field) => field_value_input(
                    renderer,
                    PartSender::Client,
                    field,
                    Some(&codec.schema),
                    axis,
                    0,
                ),
                CodecSlot::Items(items) => {
                    renderer.render_type(&items.schema, TypePosition::Request, axis, 0)
                }
            });
            output.push_str(";\n\n");
        }
    }
    output
}

/// The pair each response part codec converts between, rendered from the schema of one part's value on the application axis and the wire axis.
fn render_part_codec_pairs(
    renderer: &TypesEmitter<'_, '_>,
    codecs: &[ResponsePartCodec<'_>],
) -> String {
    let mut output = String::new();
    for codec in codecs {
        for (declared, axis) in [
            (codec.name.clone(), TypeAxis::Application),
            (format!("{}Wire", codec.name), TypeAxis::Wire),
        ] {
            write_source_metadata(&mut output, codec.source, 0);
            output.push_str("export type ");
            output.push_str(&declared);
            output.push_str(" = ");
            output.push_str(&renderer.render_type(&codec.schema, TypePosition::Response, axis, 0));
            output.push_str(";\n\n");
        }
    }
    output
}

fn render_entry_payload_pairs(
    renderer: &TypesEmitter<'_, '_>,
    plan: &OperationPlan,
    conversions: &[ResponseConversion],
) -> String {
    let mut output = String::new();
    for (response, conversion) in plan.response_table.iter().zip(conversions) {
        let ResponseConversion::PerEntry(entries) = conversion else {
            continue;
        };
        for conversion in entries {
            let entry = &response.media[conversion.index];
            for (declared, axis) in [
                (conversion.name.clone(), TypeAxis::Application),
                (format!("{}Wire", conversion.name), TypeAxis::Wire),
            ] {
                write_source_metadata(&mut output, &entry.source, 0);
                output.push_str("export type ");
                output.push_str(&declared);
                output.push_str(" = ");
                // An event pair names the event, not the payload: the schema describes what one
                // event carries, and the payload it is reached through is the stream around it.
                output.push_str(&if conversion.per_event {
                    renderer.render_type(&entry.schema, TypePosition::Response, axis, 0)
                } else {
                    response_entry_payload_type(renderer, entry, axis, 0)
                });
                output.push_str(";\n\n");
            }
        }
    }
    output
}

/// The result union's arms on one surface. `wire` asks for the pre-conversion surface `execute`
/// hands back, where every payload the conversions name declares its wire twin instead; a payload no
/// conversion names is the same declaration on both surfaces and renders identically either way.
fn response_result_arms(
    renderer: &TypesEmitter<'_, '_>,
    plan: &OperationPlan,
    stem: &str,
    conversions: &[ResponseConversion],
    wire: bool,
) -> Vec<ResultArm> {
    let mut arms = Vec::new();
    for (index, response) in plan.response_table.iter().enumerate() {
        push_response_result_arms(
            &mut arms,
            renderer,
            response,
            stem,
            conversions.get(index),
            wire,
        );
    }
    arms
}

fn push_response_result_arms(
    arms: &mut Vec<ResultArm>,
    renderer: &TypesEmitter<'_, '_>,
    response: &ResponsePlan,
    stem: &str,
    conversion: Option<&ResponseConversion>,
    wire: bool,
) {
    let status = match response.kind {
        ResponseMatchKind::Exact => response.match_key.clone(),
        ResponseMatchKind::Range | ResponseMatchKind::Default => "number".to_owned(),
    };
    let outcome = outcome_literal(response);
    let axis = if wire {
        TypeAxis::Wire
    } else {
        TypeAxis::Application
    };
    // Only computed when the response declares a header, keeping a header-less response's arms
    // free of any new allocation on this path.
    let headers_interface = response
        .has_headers
        .then(|| format!("{}Headers", response_type_name(stem, response)));
    // A content-type-discriminated payload is one arm per declared media entry, each typed to that
    // entry's own schema through the renderer the types artifact uses — so the two artifacts can
    // never render the same entry differently. Everything else keeps the status-wide alias.
    let media: Vec<(Option<String>, String)> =
        if matches!(response.payload, PayloadDisposition::Payload)
            && renders_payload_inline(response)
        {
            response
                .media
                .iter()
                .enumerate()
                .map(|(index, entry)| {
                    (
                        // A non-discriminated branch has exactly one concrete entry and carries no
                        // `contentType` discriminant, so only the discriminated form names it.
                        response
                            .content_type_discriminated
                            .then(|| entry.content_type.clone()),
                        // A converting entry names the pair this module declares for it, so the arm
                        // and the codec that produces it read one declaration rather than two
                        // renderings of the same schema.
                        match entry_payload_alias(conversion, index) {
                            Some(alias) if wire => format!("{alias}Wire"),
                            Some(alias) => alias.to_owned(),
                            None => response_entry_payload_type(renderer, entry, axis, 2),
                        },
                    )
                })
                .collect()
        } else {
            vec![(
                None,
                response_payload_type(
                    response,
                    stem,
                    wire && matches!(conversion, Some(ResponseConversion::Whole(_))),
                ),
            )]
        };
    // `default` is the one key that spans both outcomes, so each of its media entries yields a
    // success arm and a failure arm; every other key resolves to exactly one.
    let outcomes: &[bool] = match response_body_side(response.kind, &response.match_key) {
        ResponseBody::Both => &[true, false],
        ResponseBody::Data => &[true],
        ResponseBody::Error => &[false],
    };
    for (content_type, payload) in media {
        for &ok in outcomes {
            arms.push(ResultArm {
                outcome: outcome.clone(),
                ok,
                status: status.clone(),
                payload: payload.clone(),
                content_type: content_type.clone(),
                headers_interface: headers_interface.clone(),
            });
        }
    }
}

/// The TSDoc note each multipart response branch carries.
///
/// Every clause here is a decision the OpenAPI specification does not make — it scopes the Encoding
/// Object to request bodies and says nothing about decoding a response — so the rule the generated
/// client actually follows is written at the call site rather than left for a caller to discover
/// from behaviour.
fn multipart_decoding_notes(plan: &OperationPlan) -> Vec<String> {
    let mut notes = Vec::new();
    for response in &plan.response_table {
        if !response_decodes_multipart(response) {
            continue;
        }
        for entry in &response.media {
            let multipart = match &entry.multipart {
                None => continue,
                Some(MultipartResponsePlan::Positional(plan)) => {
                    notes.push(positional_decoding_note(response, entry, plan));
                    continue;
                }
                Some(MultipartResponsePlan::Stream { slot, limit, .. }) => {
                    notes.push(stream_decoding_note(response, entry, slot, *limit));
                    continue;
                }
                Some(MultipartResponsePlan::Named(plan)) => plan,
            };
            notes.push(format!(
                "- response {} {}: each part maps to the property named by its Content-Disposition name. A part naming no declared property is kept{}; a declared property with no part is absent; a repeated name is collected into an array property and rejected for any other property; a binary part decodes to Uint8Array. Part filenames and per-part headers are not surfaced.",
                response.match_key,
                entry.media,
                if multipart.open {
                    ""
                } else {
                    " even though the schema forbids it"
                }
            ));
        }
    }
    notes
}

/// The TSDoc note of a multipart response branch decoded by position: the order rule, what fails the decode, and what an unknown part and a part's headers decode to.
fn positional_decoding_note(
    response: &ResponsePlan,
    entry: &ResponseMediaPlan,
    plan: &PositionalResponsePlan,
) -> String {
    let parts = plan.prefix.iter().chain(&plan.rest).collect::<Vec<_>>();
    let mut note = format!(
        "- response {} {}: the parts decode in order into the array, part i as item i",
        response.match_key, entry.media
    );
    if parts.iter().any(|part| part.naming != PartNaming::Unnamed) {
        note.push_str(", each to a one-member object keyed by its Content-Disposition name, which must be the property name wherever its item schema declares one");
    } else {
        note.push_str(", with no Content-Disposition read");
    }
    note.push('.');
    match (plan.required, plan.closed) {
        (0, false) => {}
        (required, false) => note.push_str(&format!(
            " A response with fewer parts than the {required} its schema requires fails to decode."
        )),
        (required, true) => note.push_str(&format!(
            " A response with fewer parts than the {required} its schema requires, or more than the {} it admits, fails to decode.",
            plan.prefix.len()
        )),
    }
    push_part_payload_notes(&mut note, &parts, "decode");
    note
}

/// The TSDoc note of a multipart response branch streamed part by part: when each part is yielded, what it decodes to and what fails the stream.
fn stream_decoding_note(
    response: &ResponsePlan,
    entry: &ResponseMediaPlan,
    slot: &PositionalResponsePart,
    limit: u64,
) -> String {
    let mut note = format!(
        "- response {} {}: each part is yielded as soon as the delimiter after it arrives, decoded as a part of a body decoded by position is",
        response.match_key, entry.media
    );
    if slot.naming == PartNaming::Unnamed {
        note.push_str(", with no Content-Disposition read");
    } else {
        note.push_str(", to a one-member object keyed by its Content-Disposition name, which must be the property name wherever its item schema declares one");
    }
    note.push_str(&format!(
        ". A part body longer than {limit} bytes, a part header block longer than 16384 bytes, or a stream that ends before its close delimiter fails the stream after the parts before the failure were yielded."
    ));
    push_part_payload_notes(&mut note, &[slot], "stream");
    note
}

/// The sentences a multipart response note carries about what its parts decode to: a part typed unknown, a binary part, a part decoded by the media it arrives under, and a part wrapped with its declared headers, whose missing required header fails the `failure` named.
fn push_part_payload_notes(note: &mut String, parts: &[&PositionalResponsePart], failure: &str) {
    if parts
        .iter()
        .any(|part| part.shape.payload == MultipartResponsePayload::Wire)
    {
        note.push_str(" A part typed unknown decodes by its own Content-Type and is never split further, so a nested multipart part decodes to its raw bytes.");
    }
    if parts
        .iter()
        .any(|part| part.shape.payload == MultipartResponsePayload::Binary)
    {
        note.push_str(" A binary part decodes to Uint8Array.");
    }
    let selected = |bytes: bool, scalar: fn(Option<ScalarPartKind>) -> bool| {
        parts.iter().any(|part| {
            part.shape.payload == MultipartResponsePayload::Selected
                && mixes_bytes(&part.shape) == bytes
                && scalar(part.shape.scalar)
        })
    };
    if selected(true, |_| true) {
        note.push_str(" A part whose media mix text and bytes decodes under the declared media its Content-Type matches, a text media to a string and a byte media to Uint8Array, and one matching none of them to its raw bytes as Uint8Array.");
    }
    if selected(false, |scalar| scalar.is_none()) {
        note.push_str(&format!(" A part whose media mix JSON and text decodes under the declared media its Content-Type matches, a JSON media as JSON and any other as its text, and one matching none of them fails the {failure}."));
    }
    if selected(false, |scalar| {
        scalar.is_some_and(|kind| {
            kind != ScalarPartKind::Never && !kind.admits_string() && !kind.admits_int64()
        })
    }) {
        note.push_str(&format!(" A number or boolean part whose media mix JSON and text decodes under the declared media its Content-Type matches, a JSON media as JSON and any other as the number or boolean its text spells, and one matching none of them fails the {failure}."));
    }
    if selected(false, |scalar| {
        scalar.is_some_and(|kind| kind.admits_int64() && !kind.admits_string())
    }) {
        note.push_str(&format!(" An int64 or boolean part whose media mix JSON and text decodes under the declared media its Content-Type matches, a JSON media as JSON and any other as the int64 its digits spell or the boolean its text spells, and one matching none of them fails the {failure}."));
    }
    if selected(false, |scalar| {
        scalar.is_some_and(|kind| kind.admits_string() && !kind.admits_int64())
    }) {
        note.push_str(&format!(" A part admitting a number or boolean and a closed set of strings whose media mix JSON and text decodes under the declared media its Content-Type matches, a JSON media as JSON and any other as the number or boolean its text spells or else as its text, except the text null, which fails the {failure} unless it is one of the part's strings, and one matching none of them fails the {failure}."));
    }
    if selected(false, |scalar| {
        scalar.is_some_and(|kind| kind.admits_string() && kind.admits_int64())
    }) {
        note.push_str(&format!(" A part admitting an int64 or boolean and a closed set of strings whose media mix JSON and text decodes under the declared media its Content-Type matches, a JSON media as JSON and any other as the int64 its digits spell or the boolean its text spells or else as its text, except the text null, which fails the {failure} unless it is one of the part's strings, and one matching none of them fails the {failure}."));
    }
    if selected(false, |scalar| scalar == Some(ScalarPartKind::Never)) {
        note.push_str(&format!(" A part admitting only null or nothing whose media mix JSON and text decodes under a JSON media as JSON, and fails the {failure} under any other media or a Content-Type matching none of them, since a text part never decodes to null."));
    }
    if parts.iter().any(|part| !part.headers.is_empty()) {
        note.push_str(&format!(" A part whose Encoding Object declares headers decodes to an object of its body and those headers, as the raw strings received; a missing required header fails the {failure}."));
    }
}

/// The payload type one declared media entry renders to. A multipart entry is the decoded object;
/// everything else goes through the types artifact's own rule, so the two artifacts cannot render
/// the same non-multipart entry differently.
/// The type one inline-rendered media entry's payload declares on the given surface.
///
/// The axis is the caller's, not a constant: an entry the transform layer converts declares its wire
/// twin on the pre-conversion surface `execute` hands back, and its application form on the surface
/// the caller sees. Rendering both from one axis would have the conversion read an already-decoded
/// value.
fn response_entry_payload_type(
    renderer: &TypesEmitter<'_, '_>,
    entry: &ResponseMediaPlan,
    axis: TypeAxis,
    indent: usize,
) -> String {
    match &entry.multipart {
        // The parts of a body decoded by name or by position come out of the runtime already converted, by a hook or by their text's scalar, so the pre-conversion surface `execute` returns carries them as the caller sees them.
        Some(plan @ (MultipartResponsePlan::Named(_) | MultipartResponsePlan::Positional(_))) => {
            render_response_plan_type(renderer, plan, TypeAxis::Application, indent)
        }
        Some(plan) => render_response_plan_type(renderer, plan, axis, indent),
        None => renderer.media_payload_type(
            media_essence(&entry.media),
            &entry.schema,
            entry.decoder.stream(),
            TypePosition::Response,
            axis,
            indent,
        ),
    }
}

/// The component types the inline-rendered payload of one entry actually names. A binary part
/// renders as `Uint8Array` and never reaches its schema, so walking the whole entry schema would
/// import a component nothing reads.
fn collect_response_entry_imports(
    renderer: &TypesEmitter<'_, '_>,
    entry: &ResponseMediaPlan,
    axis: TypeAxis,
    imports: &mut BTreeMap<String, BTreeSet<String>>,
) {
    // A part header renders `string` whatever its schema, so only the part bodies name components.
    let shapes = match &entry.multipart {
        None => {
            renderer.collect_operation_imports(
                &entry.schema,
                TypePosition::Response,
                axis,
                imports,
            );
            return;
        }
        Some(plan) => response_plan_shapes(plan),
    };
    collect_response_shape_imports(renderer, shapes, imports);
}

/// The components the decoded parts' types name: a nested part's own parts rather than its schema, since it renders them.
fn collect_response_shape_imports<'a>(
    renderer: &TypesEmitter<'_, '_>,
    shapes: impl IntoIterator<Item = &'a MultipartResponseShape>,
    imports: &mut BTreeMap<String, BTreeSet<String>>,
) {
    for shape in shapes {
        match &shape.nested {
            Some(plan) => {
                collect_response_shape_imports(renderer, response_plan_shapes(plan), imports)
            }
            // A part decoded by its media names its schema only through a JSON media.
            None if shape.payload != MultipartResponsePayload::Binary
                && (shape.payload != MultipartResponsePayload::Selected
                    || shape
                        .selected
                        .iter()
                        .any(|(_, payload)| *payload == PayloadKind::Json)) =>
            {
                renderer.collect_operation_imports(
                    &shape.schema,
                    TypePosition::Response,
                    TypeAxis::Application,
                    imports,
                );
            }
            None => {}
        }
    }
}

/// Every part shape a multipart response plan renders: the declared parts and, where the type is open, the fallback; or every slot.
pub(super) fn response_plan_shapes(plan: &MultipartResponsePlan) -> Vec<&MultipartResponseShape> {
    match plan {
        MultipartResponsePlan::Named(multipart) => multipart
            .parts
            .iter()
            .map(|part| &part.shape)
            .chain(multipart.open.then_some(&multipart.additional))
            .collect(),
        MultipartResponsePlan::Positional(plan) => plan
            .prefix
            .iter()
            .chain(&plan.rest)
            .map(|part| &part.shape)
            .collect(),
        MultipartResponsePlan::Stream { slot, .. } => vec![&slot.shape],
    }
}

/// The object type a decoded `multipart/form-data` body inhabits: one property per declared schema
/// property, plus an index signature when the schema admits undeclared ones.
///
/// The index signature's type unions in every declared property type. TypeScript requires each
/// declared property to be assignable to the index type, and a part-by-part classification routinely
/// produces a mix (`Uint8Array` next to `string`) that no single member covers.
fn render_multipart_response_type(
    renderer: &TypesEmitter<'_, '_>,
    plan: &NamedMultipartResponsePlan,
    axis: TypeAxis,
    indent: usize,
) -> String {
    let parts = plan
        .parts
        .iter()
        .map(|part| {
            (
                part,
                render_multipart_part_type(renderer, &part.shape, axis, indent + 2),
            )
        })
        .collect::<Vec<_>>();
    if parts.is_empty() && !plan.open {
        return "{}".to_owned();
    }
    let mut output = String::from("{\n");
    for (part, rendered) in &parts {
        push_indent(&mut output, indent + 2);
        output.push_str(&render_property_key(&part.name));
        if !part.required {
            output.push('?');
        }
        output.push_str(": ");
        output.push_str(rendered);
        output.push_str(";\n");
    }
    if plan.open {
        let fallback = render_multipart_part_type(renderer, &plan.additional, axis, indent + 2);
        // `unknown` absorbs every other member, so the widening union is only built when the
        // fallback is something a declared property could fail to satisfy.
        let mut members = vec![fallback.clone()];
        if fallback != "unknown" {
            for (_, rendered) in &parts {
                if !members.contains(rendered) {
                    members.push(rendered.clone());
                }
            }
        }
        push_indent(&mut output, indent + 2);
        output.push_str("[key: string]: ");
        output.push_str(&members.join(" | "));
        output.push_str(";\n");
    }
    push_indent(&mut output, indent);
    output.push('}');
    output
}

/// The array a multipart response decoded by position inhabits: a tuple of its prefix slots, the ones past the required count optional, then the rest slot repeated; a response with no prefix is just the rest's array.
/// A slot is its part's value, a one-member object for array-modelled `multipart/form-data`, or `{ body; headers }` where the part surfaces declared headers, each a raw `string`.
fn render_positional_response_type(
    renderer: &TypesEmitter<'_, '_>,
    plan: &PositionalResponsePlan,
    axis: TypeAxis,
    indent: usize,
) -> String {
    let part_type =
        |part: &PositionalResponsePart| render_positional_part_type(renderer, part, axis, indent);
    let mut slots = plan
        .prefix
        .iter()
        .enumerate()
        .map(|(index, part)| {
            let rendered = part_type(part);
            if index < plan.required {
                rendered
            } else {
                format!("{}?", parenthesize_slot(rendered))
            }
        })
        .collect::<Vec<_>>();
    if let Some(rest) = &plan.rest {
        let rendered = parenthesize_slot(part_type(rest));
        if slots.is_empty() {
            return format!("{rendered}[]");
        }
        slots.push(format!("...{rendered}[]"));
    }
    format!("[{}]", slots.join(", "))
}

/// The type one part decoded by position or streamed inhabits: its value, a one-member object for `multipart/form-data`, or `{ body; headers }` where the part surfaces declared headers, each a raw `string`.
fn render_positional_part_type(
    renderer: &TypesEmitter<'_, '_>,
    part: &PositionalResponsePart,
    axis: TypeAxis,
    indent: usize,
) -> String {
    let value = render_multipart_part_type(renderer, &part.shape, axis, indent);
    match &part.naming {
        PartNaming::Named(name) => format!("{{ {}: {value} }}", render_property_key(name)),
        PartNaming::Caller => format!("{{ [name: string]: {value} }}"),
        PartNaming::Unnamed if part.headers.is_empty() => value,
        PartNaming::Unnamed => {
            let headers = part
                .headers
                .iter()
                .map(|header| {
                    format!(
                        "{}{}: string",
                        render_property_key(&header.name),
                        if header.required { "" } else { "?" }
                    )
                })
                .collect::<Vec<_>>()
                .join("; ");
            format!("{{ body: {value}; headers: {{ {headers} }} }}")
        }
    }
}

/// The type a multipart response plan decodes to: an object of named parts, a tuple of parts by position, or a stream of parts.
fn render_response_plan_type(
    renderer: &TypesEmitter<'_, '_>,
    plan: &MultipartResponsePlan,
    axis: TypeAxis,
    indent: usize,
) -> String {
    match plan {
        MultipartResponsePlan::Named(plan) => {
            render_multipart_response_type(renderer, plan, axis, indent)
        }
        MultipartResponsePlan::Positional(plan) => {
            render_positional_response_type(renderer, plan, axis, indent)
        }
        // Always the application surface, as every stream's items are.
        MultipartResponsePlan::Stream { slot, .. } => format!(
            "AsyncIterable<{}>",
            render_positional_part_type(renderer, slot, TypeAxis::Application, indent)
        ),
    }
}

/// One decoded part's type. Binary is the only kind whose runtime value leaves the JSON data model,
/// so it is the only kind that overrides the schema's own rendering — matching the request side,
/// where a binary upload field renders as `Blob | File` instead of its `type: string` schema.
fn render_multipart_part_type(
    renderer: &TypesEmitter<'_, '_>,
    shape: &MultipartResponseShape,
    axis: TypeAxis,
    indent: usize,
) -> String {
    if let Some(plan) = &shape.nested {
        let nested = render_response_plan_type(renderer, plan, axis, indent);
        return if shape.repeated {
            format!("({nested})[]")
        } else {
            nested
        };
    }
    if shape.payload == MultipartResponsePayload::Binary {
        return if shape.repeated {
            "Uint8Array[]".to_owned()
        } else {
            "Uint8Array".to_owned()
        };
    }
    // A constrained part whose media mix JSON and text decodes to the value its schema types under every media it lists, JSON `null` included, its text being a string or the scalar its `ScalarPartKind` converts it to.
    if shape.payload == MultipartResponsePayload::Selected && mixes_bytes(shape) {
        // Text media decode to a string, byte media to bytes, and JSON media to the value the schema types, one item of it for a part repeated by name.
        let schema = if shape.repeated {
            schema_array_items(renderer.model, &shape.schema, &mut HashSet::new())
                .unwrap_or(&shape.schema)
        } else {
            &shape.schema
        };
        let mut members: Vec<String> = Vec::new();
        for (_, payload) in &shape.selected {
            let member = match payload {
                PayloadKind::Text => "string".to_owned(),
                PayloadKind::Binary => "Uint8Array".to_owned(),
                PayloadKind::Json => {
                    renderer.render_type(schema, TypePosition::Response, axis, indent)
                }
            };
            if !members.contains(&member) {
                members.push(member);
            }
        }
        let union = members.join(" | ");
        return if shape.repeated {
            format!("({union})[]")
        } else {
            union
        };
    }
    match shape.decoded {
        PartDecodedType::Schema => {
            renderer.render_type(&shape.schema, TypePosition::Response, axis, indent)
        }
        // A text part never decodes to `null`; a part repeated by name drops it from each item, as the array itself always arrives.
        PartDecodedType::WithoutNull if shape.repeated => {
            let item = repeated_item_type(&shape.schema, |schema| {
                renderer.render_type(schema, TypePosition::Response, axis, indent)
            });
            format!("{NULL_EXCLUDING_GENERIC}<{item}>[]")
        }
        PartDecodedType::WithoutNull => format!(
            "{NULL_EXCLUDING_GENERIC}<{}>",
            renderer.render_type(&shape.schema, TypePosition::Response, axis, indent)
        ),
    }
}

/// The type of one item of a part repeated by name, from its array schema: the items' own type for an inline array, and otherwise the rendered schema indexed by `number` once the `null` a component may admit beside its array is dropped, since `null` has no index signature, so a `$ref` to an array component keeps naming the component the module imports.
pub(super) fn repeated_item_type(
    schema: &SchemaNode,
    render: impl Fn(&SchemaNode) -> String,
) -> String {
    match schema {
        SchemaNode::Array { items, .. } => render(items),
        _ => format!("{NULL_EXCLUDING_GENERIC}<{}>[number]", render(schema)),
    }
}

fn render_result_type(
    arms: &[ResultArm],
    plan: &OperationPlan,
    stem: &str,
    suffix: &str,
) -> String {
    let mut output = String::new();
    output.push_str("export type ");
    output.push_str(stem);
    output.push_str("Result");
    output.push_str(suffix);
    output.push_str(" =\n");
    for arm in arms {
        write_response_result_arm(&mut output, arm);
    }
    output
        .push_str("  | { outcome: \"unmatched\"; ok: false; status: number; error: UnknownHttpError; meta: ResponseMeta }\n");
    output.push_str("  | ResponsePhaseFailure<");
    output.push_str(&outcome_space(plan));
    output.push_str(">\n");
    output.push_str("  | RequestPhaseFailure;\n");
    output
}

/// The operation's declared-key literal union, as `ResponsePhaseFailure`'s `Match` argument.
/// `never` when the operation documents no response at all, which leaves those arms' `match` as
/// `null` — the only branch identity there is.
fn outcome_space(plan: &OperationPlan) -> String {
    if plan.response_table.is_empty() {
        return "never".to_owned();
    }
    plan.response_table
        .iter()
        .map(outcome_literal)
        .collect::<Vec<_>>()
        .join(" | ")
}

/// The `outcome` value one declared response is keyed on: an exact status is the number literal a
/// caller writes as `case 200:`, a range or `default` key its own string literal.
fn outcome_literal(response: &ResponsePlan) -> String {
    match response.kind {
        // Exact keys are three ASCII digits with a 1-5 lead, so they are always valid — and
        // leading-zero-free — TypeScript number literals.
        ResponseMatchKind::Exact => response.match_key.clone(),
        ResponseMatchKind::Range | ResponseMatchKind::Default => {
            render_ts_string(&response.match_key)
        }
    }
}

fn write_response_result_arm(output: &mut String, arm: &ResultArm) {
    output.push_str("  | { outcome: ");
    output.push_str(&arm.outcome);
    output.push_str("; ok: ");
    output.push_str(if arm.ok { "true" } else { "false" });
    output.push_str("; status: ");
    output.push_str(&arm.status);
    output.push_str(if arm.ok { "; data: " } else { "; error: " });
    output.push_str(&arm.payload);
    if let Some(content_type) = &arm.content_type {
        output.push_str("; contentType: ");
        output.push_str(&render_ts_string(content_type));
    }
    output.push_str("; meta: ");
    output.push_str(&meta_type(arm.headers_interface.as_deref()));
    output.push_str(" }\n");
}

/// The `meta` type one arm carries: plain `ResponseMeta`, or the narrowing intersection when that
/// arm's response declares headers. Shared with the `orThrow` envelope so the typed headers
/// reachable through the result form's `meta.headers` are equally reachable through the thrown
/// form's resolved `.meta.headers`.
fn meta_type(headers_interface: Option<&str>) -> String {
    match headers_interface {
        Some(interface_name) => format!(
            "ResponseMeta & {{ readonly headers: TypedHeaders<keyof {interface_name} & string> }}"
        ),
        None => "ResponseMeta".to_owned(),
    }
}

fn response_payload_type(response: &ResponsePlan, stem: &str, wire: bool) -> String {
    match response.payload {
        PayloadDisposition::NoPayload | PayloadDisposition::StaticBodyless => {
            "undefined".to_owned()
        }
        PayloadDisposition::Payload => {
            let name = response_type_name(stem, response);
            if wire { format!("{name}Wire") } else { name }
        }
    }
}

pub(super) fn response_type_name(stem: &str, response: &ResponsePlan) -> String {
    let suffix = match response.kind {
        ResponseMatchKind::Exact | ResponseMatchKind::Range => {
            response.match_key.to_ascii_uppercase()
        }
        ResponseMatchKind::Default => "Default".to_owned(),
    };
    format!("{stem}Response{suffix}")
}

/// Which side of the `ok` split a declared response key resolves to: a 2xx exact status or a
/// `2XX`-style range carries the success payload, any other declared status the error payload, and
/// `default` spans both because one `default` branch can cover 2xx and non-2xx statuses alike.
/// One classification for both readers — the arm writer, which turns it into how many arms the key
/// emits, and the validation binding, which turns it into which field it checks.
pub(super) fn response_body_side(kind: ResponseMatchKind, match_key: &str) -> ResponseBody {
    let successful = match kind {
        ResponseMatchKind::Default => return ResponseBody::Both,
        ResponseMatchKind::Exact => match_key
            .parse::<u16>()
            .is_ok_and(|status| (200..=299).contains(&status)),
        ResponseMatchKind::Range => match_key.starts_with('2'),
    };
    if successful {
        ResponseBody::Data
    } else {
        ResponseBody::Error
    }
}

/// The `orThrow` resolved type: one `{ data, meta }` envelope per distinct success arm, deduped on
/// the whole envelope so two arms differing only in `contentType` collapse. `never` when the
/// operation documents no successful response — the form can then only throw.
fn successful_envelope_union(arms: &[ResultArm]) -> String {
    let mut envelopes = Vec::new();
    for arm in arms {
        if !arm.ok {
            continue;
        }
        let envelope = format!(
            "{{ data: {}; meta: {} }}",
            arm.payload,
            meta_type(arm.headers_interface.as_deref())
        );
        if !envelopes.contains(&envelope) {
            envelopes.push(envelope);
        }
    }
    if envelopes.is_empty() {
        "never".to_owned()
    } else {
        envelopes.join(" | ")
    }
}

/// The generated functions a descriptor hands the runtime: each response stream's per-item check, each response conversion, and each request part or item codec.
#[derive(Clone, Copy)]
struct DescriptorHooks<'a, 'plan> {
    event_checks: &'a [EventCheck],
    response_transforms: &'a [ResponseTransform],
    slot_codecs: &'a [SlotCodec<'plan>],
    part_codecs: &'a [ResponsePartCodec<'plan>],
}

fn write_descriptor(
    output: &mut String,
    model: &EmissionModel<'_>,
    operation: &Operation,
    plan: &OperationPlan,
    allocated_name: &str,
    hooks: DescriptorHooks<'_, '_>,
) {
    let DescriptorHooks {
        event_checks,
        response_transforms,
        slot_codecs,
        part_codecs,
    } = hooks;
    output.push_str("const descriptor: OperationDescriptor = {\n  operationId: ");
    output.push_str(&render_ts_string(
        operation.operation_id.as_deref().unwrap_or(allocated_name),
    ));
    output.push_str(",\n  method: ");
    output.push_str(&render_ts_string(&operation.wire_method()));
    output.push_str(",\n  path: [\n");
    for segment in &operation.path_template {
        output.push_str("    [{ kind: \"literal\", text: \"/\" }");
        for part in &segment.parts {
            match part {
                SegmentPart::Literal(text) => {
                    output.push_str(", { kind: \"literal\", text: ");
                    output.push_str(&render_ts_string(text));
                    output.push_str(" }");
                }
                SegmentPart::Param(name) => {
                    output.push_str(", { kind: \"param\", name: ");
                    output.push_str(&render_ts_string(name));
                    output.push_str(" }");
                }
            }
        }
        output.push_str("],\n");
    }
    output.push_str("  ],\n  params: ");
    let parameters = planned_parameters(operation, plan);
    if parameters.is_empty() {
        output.push_str("[]");
    } else {
        output.push_str("[\n");
        for (_, parameter, parameter_plan) in parameters {
            output.push_str("    { name: ");
            output.push_str(&render_ts_string(&parameter_plan.name));
            output.push_str(", location: ");
            output.push_str(&render_ts_string(super::parameter_group_name(
                parameter_plan.resolved.location.into(),
            )));
            output.push_str(", required: ");
            output.push_str(if parameter.required { "true" } else { "false" });
            output.push_str(", serialize: ");
            output.push_str(helper_export_name(parameter_plan.resolved.helper));
            output.push_str(", allowReserved: ");
            output.push_str(if parameter_plan.resolved.allow_reserved {
                "true"
            } else {
                "false"
            });
            // Content JSON serializers take the raw typed value, so the transport skips its
            // `ParamValue` guard and forwards it unchecked; the flag is absent otherwise.
            if parameter_plan.resolved.helper.is_content_json() {
                output.push_str(", content: true");
            }
            output.push_str(" },\n");
        }
        output.push_str("  ]");
    }
    if let Some(querystring) = &plan.querystring_plan {
        output.push_str(",\n  querystring: { required: ");
        output.push_str(if querystring.required {
            "true"
        } else {
            "false"
        });
        output.push_str(", encode: ");
        output.push_str(querystring_encoder_name(&querystring.encoding));
        if let QuerystringEncoding::FormUrlencoded { fields } = &querystring.encoding {
            output.push_str("([\n");
            write_urlencoded_fields(output, fields, 4);
            output.push_str("  ])");
        }
        output.push_str(" }");
    }
    output.push_str(",\n  body: ");
    if let Some(body) = &plan.body_plan {
        // Only an optional body is wrapped, so an operation whose body is required keeps the bare encoder.
        let optional = body_is_optional(operation);
        if optional {
            output.push_str("optionalBody(");
        }
        write_body_descriptor(output, model, body, 2, slot_codecs);
        if optional {
            output.push(')');
        }
    } else {
        output.push_str("null");
    }
    output.push_str(",\n  accept: ");
    output.push_str(
        &plan
            .accept
            .as_ref()
            .map_or_else(|| "null".to_owned(), |value| render_ts_string(value)),
    );
    output.push_str(",\n  credentialHeaders: [");
    output.push_str(
        &plan
            .credential_headers
            .iter()
            .map(|header| render_ts_string(header))
            .collect::<Vec<_>>()
            .join(", "),
    );
    output.push(']');
    // Only beside a `style: cookie` parameter, so every other descriptor keeps its bytes.
    if !plan.credential_cookies.is_empty() {
        output.push_str(",\n  credentialCookies: [");
        output.push_str(
            &plan
                .credential_cookies
                .iter()
                .map(|name| render_ts_string(name))
                .collect::<Vec<_>>()
                .join(", "),
        );
        output.push(']');
    }
    output.push_str(",\n  security: ");
    output.push_str(&security_field(&plan.auth_plan));
    output.push_str(",\n  responses: [\n");
    for (response_index, response) in plan.response_table.iter().enumerate() {
        output.push_str("    { match: ");
        output.push_str(&render_ts_string(&response.match_key));
        output.push_str(", kind: ");
        output.push_str(&render_ts_string(match response.kind {
            ResponseMatchKind::Exact => "exact",
            ResponseMatchKind::Range => "range",
            ResponseMatchKind::Default => "default",
        }));
        output.push_str(", status: ");
        if response.kind == ResponseMatchKind::Exact {
            output.push_str(&response.match_key);
        } else {
            output.push_str("null");
        }
        output.push_str(", bodyless: ");
        output.push_str(
            if matches!(response.payload, PayloadDisposition::StaticBodyless) {
                "true"
            } else {
                "false"
            },
        );
        output.push_str(", media: [");
        // A statically bodyless branch drops its streaming entries: the contract is that such a
        // branch never forms a streaming branch or creates a handle, so naming a reader for one
        // would be a promise the runtime cannot keep — and it would drag the event parser into a
        // client that never reads a stream. Buffered entries stay exactly where they were, so no
        // non-streaming descriptor moves a byte.
        let bodyless = matches!(response.payload, PayloadDisposition::StaticBodyless);
        output.push_str(
            &response
                .media
                .iter()
                .enumerate()
                .filter(|(_, media)| !(bodyless && media.decoder.is_streaming()))
                .map(|(media_index, media)| {
                    let on_event = event_checks.iter().find(|check| {
                        check.response_index == response_index && check.media_index == media_index
                    });
                    let hooked = part_codecs
                        .iter()
                        .filter(|codec| {
                            codec.response_index == response_index
                                && codec.media_index == media_index
                        })
                        .collect::<Vec<_>>();
                    let lossless_int64 = !media.decoder.is_streaming()
                        && media.multipart.is_none()
                        && carries_lossless_reviver(model, response, media, on_event, false);
                    let outcome = outcome_literal(response);
                    let reviver = lossless_int64.then(|| {
                        // The transform planner creates a reviver on this response/media entry
                        // whenever `lossless_int64` is true.
                        response_transforms
                            .iter()
                            .find(|transform| {
                                transform.outcome == outcome
                                    && transform.content_type.as_deref().is_none_or(
                                        |content_type| *content_type == media.content_type,
                                    )
                            })
                            .and_then(|transform| transform.reviver.as_deref())
                            .expect("an int64 JSON response has a path-scoped reviver")
                    });
                    format!(
                        "[{}, {}]",
                        render_ts_string(&media.content_type),
                        render_response_decoder(media, on_event, reviver, &hooked)
                    )
                })
                .collect::<Vec<_>>()
                .join(", "),
        );
        output.push_str("], hasContentTypeDiscriminant: ");
        output.push_str(if response.content_type_discriminated {
            "true"
        } else {
            "false"
        });
        output.push_str(" },\n");
    }
    output.push_str("  ],\n  baseUrl: ");
    write_base_url(output, &plan.base_url);
    output.push_str(",\n  fetchDefaults: ");
    // Operation client emission is reachable only from the enabled client artifact pipeline.
    write_fetch_defaults(
        output,
        &model
            .config
            .client
            .as_ref()
            .expect("client emission requires client config")
            .fetch_options,
    );
    output.push_str(",\n};\n");
}

/// Whether the alias is the unconditional `[options?: CallOptions]` form: `runtime` mode, an
/// unsecured operation, or an anonymous alternative present. The complement drives both the
/// conditional alias emission and the extra runtime-type imports.
fn call_args_is_unconditional(auth_plan: &[AuthAlternative], enforcement: AuthEnforcement) -> bool {
    enforcement != AuthEnforcement::Types
        || auth_plan.is_empty()
        || auth_plan.iter().any(|alternative| alternative.is_empty())
}

/// The `<Op>CallArgs<S>` alias plus any helper type it needs, terminated by a newline. In `types`
/// mode a secured operation with no anonymous alternative narrows the trailing options element by
/// whether `S` proves an alternative satisfied; every other case — `runtime` mode, unsecured, or an
/// anonymous alternative present — leaves the options element optional.
///
/// The satisfied fall-throughs and the widened branch resolve to a NAMED tuple, never an inlined
/// one: TypeScript will not accept a call argument against the deferred conditional under an
/// unconstrained `S` unless those outcomes share a named alias. A pure function of the plan for
/// byte-identical reruns.
fn render_call_args(
    auth_plan: &[AuthAlternative],
    enforcement: AuthEnforcement,
    stem: &str,
) -> String {
    if call_args_is_unconditional(auth_plan, enforcement) {
        // The parameter is kept so every operation's alias has the same arity and an explicit
        // instantiation still resolves, and `_`-prefixed so `noUnusedParameters` in a consumer's
        // project does not report the one alias body that never mentions it.
        return format!(
            "export type {stem}CallArgs<_S extends string> = [options?: CallOptions];\n"
        );
    }
    let widened_tuple = auth_options_tuple(auth_plan, full_rec);
    let mut out = String::new();
    let (widened_branch, required_terminal) =
        if auth_plan.iter().all(|alternative| alternative.len() == 1) {
            // Single-member alternatives make the missing record identical to the full record, so
            // one S-independent `Req` tuple serves both the widened branch and every satisfied
            // fall-through.
            out.push_str(&format!("type Req = {widened_tuple};\n"));
            ("Req".to_owned(), "Req".to_owned())
        } else {
            // A multi-member alternative makes the missing record depend on `S`, so it is factored
            // into a parameterized `Missing<S>`; the widened branch stays the concrete full record.
            let missing = auth_record_union(auth_plan, missing_rec);
            out.push_str(&format!("type Missing<S extends string> = {missing};\n"));
            (
                widened_tuple,
                "[options: CallOptions & { auth: Missing<S> }]".to_owned(),
            )
        };
    let chain = call_args_chain(auth_plan, 0, &required_terminal);
    out.push_str(&format!(
        "export type {stem}CallArgs<S extends string> = [string] extends [S] ? {widened_branch} : {chain};\n"
    ));
    out
}

/// `[options: CallOptions & { auth: <render(A1)> | <render(A2)> | ... }]` over the alternatives.
fn auth_options_tuple(
    auth_plan: &[AuthAlternative],
    render: fn(&[AuthSchemeUse]) -> String,
) -> String {
    format!(
        "[options: CallOptions & {{ auth: {} }}]",
        auth_record_union(auth_plan, render)
    )
}

/// `<render(A1)> | <render(A2)> | ...` — the per-alternative auth record union.
fn auth_record_union(
    auth_plan: &[AuthAlternative],
    render: fn(&[AuthSchemeUse]) -> String,
) -> String {
    auth_plan
        .iter()
        .map(|alternative| render(alternative))
        .collect::<Vec<_>>()
        .join(" | ")
}

/// Every member required: `{ readonly <m1>: <Cred1>; readonly <m2>: <Cred2>; ... }`.
fn full_rec(alternative: &[AuthSchemeUse]) -> String {
    let properties = alternative
        .iter()
        .map(|scheme| {
            format!(
                "readonly {}: {}",
                render_property_key(&scheme.name),
                member_credential(&scheme.kind)
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    format!("{{ {properties} }}")
}

/// The minimal record `S` has not yet proven. A single member stays concrete (`full_rec`) — a
/// nested conditional there breaks assignability under an unconstrained `S`. Multiple members
/// intersect a per-member conditional so each name already in `S` becomes optional.
fn missing_rec(alternative: &[AuthSchemeUse]) -> String {
    if alternative.len() == 1 {
        return full_rec(alternative);
    }
    alternative
        .iter()
        .map(|scheme| {
            let credential = member_credential(&scheme.kind);
            format!(
                "([{literal} & S] extends [never] ? {{ readonly {key}: {credential} }} : {{ readonly {key}?: {credential} }})",
                literal = render_ts_string(&scheme.name),
                key = render_property_key(&scheme.name),
            )
        })
        .collect::<Vec<_>>()
        .join(" & ")
}

/// The credential type a caller supplies for one scheme in the per-call `auth` record.
fn member_credential(kind: &AuthKind) -> &'static str {
    match kind {
        AuthKind::Basic => "BasicCredential",
        AuthKind::HttpScheme { .. } => "{ credentials: string }",
        AuthKind::MutualTls => "typeof AmbientClientCertificate",
        AuthKind::ApiKeyCookie { .. } => "typeof AmbientCookieCredential",
        AuthKind::Bearer
        | AuthKind::ApiKeyHeader { .. }
        | AuthKind::ApiKeyQuery { .. }
        | AuthKind::OAuth2
        | AuthKind::OpenIdConnect => "string",
    }
}

/// Fold the alternatives first-to-last: each unproven member of `A[index]` falls through to the
/// check of `A[index + 1]`, an all-proven alternative yields optional options, and the final
/// fall-through past the last alternative is `required`.
fn call_args_chain(auth_plan: &[AuthAlternative], index: usize, required: &str) -> String {
    if index == auth_plan.len() {
        return required.to_owned();
    }
    let next = call_args_chain(auth_plan, index + 1, required);
    let next_is_conditional = index + 1 < auth_plan.len();
    call_args_member_chain(&auth_plan[index], 0, &next, next_is_conditional)
}

fn call_args_member_chain(
    members: &[AuthSchemeUse],
    index: usize,
    next: &str,
    next_is_conditional: bool,
) -> String {
    if index == members.len() {
        return "[options?: CallOptions]".to_owned();
    }
    let rest = call_args_member_chain(members, index + 1, next, next_is_conditional);
    let rendered_next = if next_is_conditional {
        format!("({next})")
    } else {
        next.to_owned()
    };
    format!(
        "[{} & S] extends [never] ? {rendered_next} : {rest}",
        render_ts_string(&members[index].name),
    )
}

/// Whether this module's `CallArgs` alias references the runtime credential types, deciding which
/// runtime imports the module needs.
fn call_args_credentials(plan: &OperationPlan, enforcement: AuthEnforcement) -> (bool, bool, bool) {
    if call_args_is_unconditional(&plan.auth_plan, enforcement) {
        return (false, false, false);
    }
    let mut basic = false;
    let mut cookie = false;
    let mut client_certificate = false;
    for alternative in &plan.auth_plan {
        for scheme in alternative {
            if matches!(scheme.kind, AuthKind::Basic) {
                basic = true;
            }
            if matches!(scheme.kind, AuthKind::ApiKeyCookie { .. }) {
                cookie = true;
            }
            if matches!(scheme.kind, AuthKind::MutualTls) {
                client_certificate = true;
            }
        }
    }
    (basic, cookie, client_certificate)
}

/// The descriptor `security` value: `[]` when unsecured, else a multi-line array whose entries are
/// the alternatives — `[]` for the anonymous option, else the ordered member objects.
/// An operation's security requirement, emitted as the resolver that satisfies it. Shipping the
/// resolver rather than the alternatives table is what keeps provider selection, RFC 6750 token
/// validation and RFC 7617 basic encoding out of an operation that declares no security at all —
/// `AuthResolver` in transport.ts carries the reasoning. An empty plan emits `null`, and nothing in
/// the auth pipeline is then reachable from the module.
fn security_field(auth_plan: &[AuthAlternative]) -> String {
    if auth_plan.is_empty() {
        return "null".to_owned();
    }
    let mut output = String::from("authAlternatives([\n");
    for alternative in auth_plan {
        output.push_str("    [");
        let members = alternative
            .iter()
            .map(render_security_member)
            .collect::<Vec<_>>()
            .join(", ");
        output.push_str(&members);
        output.push_str("],\n");
    }
    output.push_str("  ])");
    output
}

fn render_security_member(scheme: &AuthSchemeUse) -> String {
    let mut member = String::from("{ name: ");
    member.push_str(&render_ts_string(&scheme.name));
    member.push_str(", apply: ");
    member.push_str(credential_applier_name(&scheme.kind));
    if let AuthKind::HttpScheme { scheme } = &scheme.kind {
        member.push_str(", scheme: ");
        member.push_str(&render_ts_string(scheme));
    }
    if let Some(param) = auth_kind_param(&scheme.kind) {
        member.push_str(", param: ");
        member.push_str(&render_ts_string(param));
    }
    member.push_str(", scopes: [");
    member.push_str(
        &scheme
            .scopes
            .iter()
            .map(|scope| render_ts_string(scope))
            .collect::<Vec<_>>()
            .join(", "),
    );
    member.push_str("] }");
    member
}

/// The runtime credential serializer each security scheme kind is emitted as. Carrying the applier
/// on the descriptor member rather than a `kind` tag is what keeps a bearer-only client from linking
/// RFC 7617 basic encoding and the rest; `SecurityUse` in transport.ts carries the reasoning. Bearer,
/// OAuth 2.0 and OpenID Connect serialize identically, so they share one applier.
fn credential_applier_name(kind: &AuthKind) -> &'static str {
    match kind {
        AuthKind::Basic => "basicCredential",
        AuthKind::Bearer | AuthKind::OAuth2 | AuthKind::OpenIdConnect => "bearerCredential",
        AuthKind::HttpScheme { .. } => "httpSchemeCredential",
        AuthKind::ApiKeyHeader { .. } => "headerKeyCredential",
        AuthKind::ApiKeyQuery { .. } => "queryKeyCredential",
        AuthKind::ApiKeyCookie { .. } => "cookieKeyCredential",
        AuthKind::MutualTls => "mutualTlsCredential",
    }
}

fn auth_kind_param(kind: &AuthKind) -> Option<&str> {
    match kind {
        AuthKind::ApiKeyHeader { name }
        | AuthKind::ApiKeyQuery { name }
        | AuthKind::ApiKeyCookie { name } => Some(name),
        AuthKind::Basic
        | AuthKind::Bearer
        | AuthKind::HttpScheme { .. }
        | AuthKind::MutualTls
        | AuthKind::OAuth2
        | AuthKind::OpenIdConnect => None,
    }
}

/// Every value an operation module can import from `runtime/transport`, in sorted order. The kernel
/// entry points sit inline among the body encoders because the whole list is written as one import
/// clause; keeping it a fixed sorted table rather than a collected set is what makes the clause
/// byte-stable across runs without allocating a set per module. `transport_value_imports_are_sorted`
/// pins the ordering.
const TRANSPORT_VALUE_IMPORTS: [&str; 27] = [
    "authAlternatives",
    "basicCredential",
    "bearerCredential",
    "binaryBody",
    "cookieKeyCredential",
    "discriminatedBody",
    "execute",
    "executeOrThrow",
    "headerKeyCredential",
    "httpSchemeCredential",
    "iterableBody",
    "jsonBody",
    "jsonQuerystring",
    "multipartBody",
    "multipartStreamBody",
    "mutualTlsCredential",
    "optionalBody",
    "positionalMultipartBody",
    "positionalPartValues",
    "queryKeyCredential",
    "selectsUploadMedia",
    "serializedQuerystring",
    "streamBody",
    "textBody",
    "textQuerystring",
    "urlencodedBody",
    "urlencodedQuerystring",
];

/// The name's slot in `TRANSPORT_VALUE_IMPORTS`. Looked up rather than hand-numbered so adding an
/// import cannot silently renumber the others.
fn transport_import_index(name: &str) -> usize {
    // Callers pass either a literal from this table, `body_encoder_name` or `querystring_encoder_name`, whose match arms are entries in the same table.
    TRANSPORT_VALUE_IMPORTS
        .iter()
        .position(|candidate| *candidate == name)
        .expect("every transport value import is listed in TRANSPORT_VALUE_IMPORTS")
}

/// Whether the operation declares a request body the caller may omit, which `optionalBody` carries to the transport.
fn body_is_optional(operation: &Operation) -> bool {
    operation
        .request_body
        .as_ref()
        .is_some_and(|body| !body.required)
}

/// The runtime encoder each body kind is emitted as. Shipping the encoder through the descriptor —
/// rather than a `kind` tag the transport would have to branch on — is what keeps an operation from
/// linking the body kinds it does not declare; `BodyEncoder` in transport.ts carries the reasoning.
fn body_encoder_name(plan: &BodyPlan) -> &'static str {
    match plan {
        BodyPlan::Json { .. } => "jsonBody",
        BodyPlan::TopLevelText { .. } => "textBody",
        BodyPlan::TopLevelBinary { .. } => "binaryBody",
        BodyPlan::TopLevelStream { items: None, .. } => "streamBody",
        BodyPlan::TopLevelStream { items: Some(_), .. } | BodyPlan::Sequence { .. } => {
            "iterableBody"
        }
        BodyPlan::FormUrlencoded { .. } => "urlencodedBody",
        BodyPlan::Multipart { .. } => "multipartBody",
        BodyPlan::PositionalMultipart { .. } => "positionalMultipartBody",
        BodyPlan::MultipartSequence { .. } => "multipartStreamBody",
        BodyPlan::ContentTypeDiscriminated { .. } => "discriminatedBody",
    }
}

/// The runtime encoder a querystring's descriptor names, called with its fields when form-urlencoded.
fn querystring_encoder_name(encoding: &QuerystringEncoding) -> &'static str {
    match encoding {
        QuerystringEncoding::FormUrlencoded { .. } => "urlencodedQuerystring",
        QuerystringEncoding::Json => "jsonQuerystring",
        QuerystringEncoding::Text => "textQuerystring",
        QuerystringEncoding::CallerSerialized => "serializedQuerystring",
    }
}

/// Marks every encoder an operation's body descriptor names, including the arm encoders a
/// content-discriminated body reaches.
fn mark_body_encoders(plan: &BodyPlan, wanted: &mut [bool; TRANSPORT_VALUE_IMPORTS.len()]) {
    wanted[transport_import_index(body_encoder_name(plan))] = true;
    if let BodyPlan::ContentTypeDiscriminated { arms, .. } = plan {
        for arm in arms {
            mark_body_encoders(&arm.plan, wanted);
        }
    }
}

fn write_body_descriptor(
    output: &mut String,
    model: &EmissionModel<'_>,
    plan: &BodyPlan,
    indent: usize,
    codecs: &[SlotCodec<'_>],
) {
    match plan {
        BodyPlan::Json { media, .. }
        | BodyPlan::TopLevelText { media, .. }
        | BodyPlan::TopLevelBinary { media, .. }
        | BodyPlan::TopLevelStream {
            media, items: None, ..
        } => {
            write_simple_body(output, body_encoder_name(plan), media);
        }
        BodyPlan::TopLevelStream {
            media,
            items: Some(items),
            ..
        }
        | BodyPlan::Sequence { media, items, .. } => {
            output.push_str("iterableBody(");
            output.push_str(&render_ts_string(media));
            output.push_str(", ");
            output.push_str(sequence_encoder(items.kind).1);
            if let Some(codec) = codecs.iter().find(|codec| codec.converts_items(items)) {
                output.push_str(", encode");
                output.push_str(&codec.name);
            }
            output.push(')');
        }
        BodyPlan::FormUrlencoded { media, fields, .. } => {
            output.push_str("urlencodedBody(");
            output.push_str(&render_ts_string(media));
            output.push_str(", [\n");
            write_urlencoded_fields(output, fields, indent + 2);
            push_indent(output, indent);
            output.push_str("])");
        }
        BodyPlan::Multipart { media, fields, .. } => {
            output.push_str("multipartBody([\n");
            for field in fields {
                push_indent(output, indent + 2);
                write_multipart_field(output, model, field, codecs);
                output.push_str(",\n");
            }
            push_indent(output, indent);
            output.push(']');
            // The encoder's default is bare `multipart/form-data`, so only a key with parameters names itself.
            if media != "multipart/form-data" {
                output.push_str(", ");
                output.push_str(&render_ts_string(media));
            }
            output.push(')');
        }
        BodyPlan::PositionalMultipart { media, parts, .. } => {
            output.push_str("positionalMultipartBody({\n");
            push_indent(output, indent + 2);
            output.push_str("prefix: [\n");
            for part in &parts.prefix {
                push_indent(output, indent + 4);
                write_positional_part(output, model, part, codecs);
                output.push_str(",\n");
            }
            push_indent(output, indent + 2);
            output.push_str("],\n");
            push_indent(output, indent + 2);
            output.push_str("rest: ");
            match &parts.rest {
                Some(rest) => write_positional_part(output, model, rest, codecs),
                None => output.push_str("null"),
            }
            output.push_str(",\n");
            push_indent(output, indent + 2);
            output.push_str("required: ");
            output.push_str(&parts.required.to_string());
            output.push_str(",\n");
            push_indent(output, indent);
            output.push_str("}, ");
            output.push_str(&render_ts_string(media));
            output.push(')');
        }
        BodyPlan::MultipartSequence { media, part, .. } => {
            output.push_str("multipartStreamBody(");
            output.push_str(&render_ts_string(media));
            output.push_str(", ");
            write_positional_part(output, model, part, codecs);
            output.push_str(", ");
            output.push_str(sequence_encoder(SequenceKind::Multipart).1);
            output.push(')');
        }
        BodyPlan::ContentTypeDiscriminated { arms, .. } => {
            output.push_str("discriminatedBody([\n");
            for arm in arms {
                push_indent(output, indent + 2);
                output.push('[');
                output.push_str(&render_ts_string(&arm.media));
                output.push_str(", ");
                write_body_descriptor(output, model, &arm.plan, indent + 2, codecs);
                output.push_str("],\n");
            }
            push_indent(output, indent);
            output.push_str("])");
        }
    }
}

/// The field descriptors `urlencodedBody` and `urlencodedQuerystring` both take, one per line at `indent`.
fn write_urlencoded_fields(output: &mut String, fields: &[FormFieldPlan], indent: usize) {
    for field in fields {
        push_indent(output, indent);
        output.push_str("{ name: ");
        output.push_str(&render_ts_string(&field.name));
        output.push_str(", required: ");
        output.push_str(if field.required { "true" } else { "false" });
        match &field.serialization {
            FieldSerializationPlan::Style {
                style,
                explode,
                allow_reserved,
                ..
            } => {
                output.push_str(", style: ");
                output.push_str(&render_ts_string(style_name(*style)));
                output.push_str(", explode: ");
                output.push_str(if *explode { "true" } else { "false" });
                output.push_str(", allowReserved: ");
                output.push_str(if *allow_reserved { "true" } else { "false" });
            }
            FieldSerializationPlan::Content { .. } | FieldSerializationPlan::ByValue { .. } => {
                let part_media = field
                    .serialization
                    .content_media()
                    .expect("a urlencoded field is text, so it is never sent by its value");
                // A wrapped field carries the caller-selected media set; every content field carries per-media payload kinds so the descriptor is self-describing and never silently falls back to style serialization. The inner binding is the field's `PartMediaPlan`, distinct from the outer body-level `media` string.
                if field.wrapper.wrapped {
                    output.push_str(", contentType: ");
                    write_selected_content_type(output, part_media);
                }
                output.push_str(", ");
                write_payloads_array(output, part_media);
            }
        }
        output.push_str(" },\n");
    }
}

/// Renders `payloads: [...]` — the wire payload kind of each admitted media type, index-for-index
/// with the `admitted` list. The runtime picks `payloads[selected.index]` so the part Content-Type
/// and the body serialization agree on a non-first selection. The urlencoded body descriptor's
/// Content arm and the multipart field descriptor's wrapped arm both need this exact rendering.
fn write_payloads_array(output: &mut String, media: &PartMediaPlan) {
    output.push_str("payloads: [");
    output.push_str(
        &media
            .payloads
            .iter()
            .map(|payload| render_ts_string(payload.as_str()))
            .collect::<Vec<_>>()
            .join(", "),
    );
    output.push(']');
}

/// Renders `{ kind: "selected", admitted: [...] }` — the descriptor for a wrapped field whose
/// caller may pick any of `media`'s content types at call time. The urlencoded body descriptor's
/// Content arm and the multipart field descriptor's wrapped arm both need this exact rendering.
fn write_selected_content_type(output: &mut String, media: &PartMediaPlan) {
    output.push_str("{ kind: \"selected\", admitted: [");
    output.push_str(
        &media
            .values
            .iter()
            .map(|value| render_ts_string(value))
            .collect::<Vec<_>>()
            .join(", "),
    );
    output.push(']');
    if media.caller_boundary.contains(&true) {
        output.push_str(", callerBoundary: [");
        output.push_str(&render_flags(&media.caller_boundary));
        output.push(']');
    }
    output.push_str(" }");
}

/// Index-aligned flags as a comma-separated TypeScript list.
fn render_flags(flags: &[bool]) -> String {
    flags
        .iter()
        .map(bool::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

fn write_simple_body(output: &mut String, encoder: &str, media: &str) {
    output.push_str(encoder);
    output.push('(');
    output.push_str(&render_ts_string(media));
    output.push(')');
}

/// One multipart field descriptor, on one line.
fn write_multipart_field(
    output: &mut String,
    model: &EmissionModel<'_>,
    field: &FormFieldPlan,
    codecs: &[SlotCodec<'_>],
) {
    output.push_str("{ name: ");
    output.push_str(&render_ts_string(&field.name));
    output.push_str(", required: ");
    output.push_str(if field.required { "true" } else { "false" });
    output.push_str(", repeated: ");
    output.push_str(if form_field_render_schema(model, field).repeated {
        "true"
    } else {
        "false"
    });
    output.push_str(", wrapper: ");
    output.push_str(if field.wrapper.wrapped {
        "true"
    } else {
        "false"
    });
    output.push_str(", payload: ");
    output.push_str(&render_ts_string(field_payload(field)));
    write_part_content_type(output, field);
    output.push_str(", filename: ");
    output.push_str(if field.wrapper.filename {
        "true"
    } else {
        "false"
    });
    write_nested_parts(output, model, field, codecs);
    write_part_encode(output, field, codecs);
    output.push_str(" }");
}

/// The `encode` member of a part whose own codec `codecs` plans, after every other member; any other part renders none.
fn write_part_encode(output: &mut String, field: &FormFieldPlan, codecs: &[SlotCodec<'_>]) {
    if let Some(codec) = codecs.iter().find(|codec| codec.converts_part(field)) {
        output.push_str(", encode: encode");
        output.push_str(&codec.name);
    }
}

/// A nested multipart part's `nested` member: the positional plan or the field list its own body is framed from, on one line.
fn write_nested_parts(
    output: &mut String,
    model: &EmissionModel<'_>,
    field: &FormFieldPlan,
    codecs: &[SlotCodec<'_>],
) {
    match field.nested.as_ref() {
        None => {}
        Some(NestedPartsPlan::Positional(parts)) => {
            output.push_str(", nested: { prefix: [");
            for (index, part) in parts.prefix.iter().enumerate() {
                if index > 0 {
                    output.push_str(", ");
                }
                write_positional_part(output, model, part, codecs);
            }
            output.push_str("], rest: ");
            match &parts.rest {
                Some(rest) => write_positional_part(output, model, rest, codecs),
                None => output.push_str("null"),
            }
            output.push_str(", required: ");
            output.push_str(&parts.required.to_string());
            output.push_str(" }");
        }
        Some(NestedPartsPlan::Named(fields)) => {
            output.push_str(", nested: [");
            for (index, nested) in fields.iter().enumerate() {
                if index > 0 {
                    output.push_str(", ");
                }
                write_multipart_field(output, model, nested, codecs);
            }
            output.push(']');
        }
    }
}

/// One part descriptor of a body encoded by position, on one line, with the `encode` member of each part `codecs` plans a codec for; a response stream's part, which MSW writes, passes none.
pub(super) fn write_positional_part(
    output: &mut String,
    model: &EmissionModel<'_>,
    part: &PositionalPartPlan,
    codecs: &[SlotCodec<'_>],
) {
    write_part_naming(output, &part.naming);
    output.push_str(", payload: ");
    output.push_str(&render_ts_string(field_payload(&part.value)));
    write_part_content_type(output, &part.value);
    output.push_str(", wrapper: ");
    // The element is a wrapper when the caller selects the media or supplies part headers, each independent of the other.
    output.push_str(if part.value.wrapper.wrapped || !part.headers.is_empty() {
        "true"
    } else {
        "false"
    });
    write_part_headers(output, &part.headers);
    if part.value.wrapper.filename {
        output.push_str(", filename: true");
    }
    write_nested_parts(output, model, &part.value, codecs);
    write_part_encode(output, &part.value, codecs);
    output.push_str(" }");
}

/// The opening of a positional part descriptor, through its `naming`, the same in both directions.
fn write_part_naming(output: &mut String, naming: &PartNaming) {
    output.push_str("{ naming: ");
    match naming {
        PartNaming::Unnamed => output.push_str("{ kind: \"unnamed\" }"),
        PartNaming::Named(name) => {
            output.push_str("{ kind: \"named\", name: ");
            output.push_str(&render_ts_string(name));
            output.push_str(" }");
        }
        PartNaming::Caller => output.push_str("{ kind: \"caller\" }"),
    }
}

/// A positional part descriptor's `headers` member, written only when the part declares any.
pub(super) fn write_part_headers(output: &mut String, headers: &[PartHeaderPlan]) {
    if headers.is_empty() {
        return;
    }
    output.push_str(", headers: [");
    output.push_str(
        &headers
            .iter()
            .map(|header| {
                format!(
                    "{{ name: {}, required: {} }}",
                    render_ts_string(&header.name),
                    header.required
                )
            })
            .collect::<Vec<_>>()
            .join(", "),
    );
    output.push(']');
}

/// The `contentType` member of a multipart part descriptor, followed by `payloads` where the caller selects the media.
fn write_part_content_type(output: &mut String, field: &FormFieldPlan) {
    output.push_str(", contentType: ");
    match &field.serialization {
        FieldSerializationPlan::Style { .. } => output.push_str("{ kind: \"none\" }"),
        FieldSerializationPlan::Content { media, .. } if field.wrapper.wrapped => {
            // A wrapped part admits caller media selection, so ship the index-aligned payload kinds:
            // the runtime picks payloads[selected.index], keeping the part Content-Type and the body
            // serialization from disagreeing on a non-first selection. The single `payload` above
            // stays for the style and non-wrapped fixed cases, which have exactly one payload kind.
            write_selected_content_type(output, media);
            output.push_str(", ");
            write_payloads_array(output, media);
        }
        FieldSerializationPlan::ByValue { media, .. } => write_by_value_content_type(output, media),
        FieldSerializationPlan::Content { media, .. } => {
            output.push_str("{ kind: \"fixed\", value: ");
            // Content planning rejects an empty media selection before emission.
            output.push_str(&render_ts_string(
                media
                    .values
                    .first()
                    .expect("content-based fields have a media value"),
            ));
            output.push_str(" }");
        }
    }
}

/// The `contentType` of a part sent by its value (`FieldSerializationPlan::ByValue`), whose media follow the value: `{ kind: "by-value", text, json }`.
pub(super) fn write_by_value_content_type(output: &mut String, media: &ByValueMedia) {
    output.push_str("{ kind: \"by-value\", text: ");
    output.push_str(&render_ts_string(&media.text));
    output.push_str(", json: ");
    output.push_str(&render_ts_string(&media.json));
    output.push_str(" }");
}

pub(super) fn schema_array_items<'a>(
    model: &'a EmissionModel<'_>,
    schema: &'a SchemaNode,
    visited: &mut HashSet<(String, String)>,
) -> Option<&'a SchemaNode> {
    match schema {
        SchemaNode::Array { items, .. } => Some(items),
        SchemaNode::Ref { target, .. } => {
            let key = (target.source_id.clone(), target.json_pointer.clone());
            if !visited.insert(key) {
                return None;
            }
            model
                .schema_target(&target.source_id, &target.json_pointer)
                .and_then(|target| model.analyzed.ir.schemas.get(target.index))
                .and_then(|target| schema_array_items(model, &target.schema, visited))
        }
        SchemaNode::Primitive { .. }
        | SchemaNode::Finite { .. }
        | SchemaNode::Object { .. }
        | SchemaNode::Tuple { .. }
        | SchemaNode::AllOf { .. }
        | SchemaNode::OneOf { .. }
        | SchemaNode::AnyOf { .. }
        | SchemaNode::Any { .. }
        | SchemaNode::Never { .. }
        | SchemaNode::Unknown { .. } => None,
    }
}

pub(super) fn field_payload(field: &FormFieldPlan) -> &'static str {
    if field.nested.is_some() {
        return "multipart";
    }
    match &field.serialization {
        FieldSerializationPlan::Content { media, .. } => media_payload(media),
        // The runtime picks the payload from the value, and `text` names the one a value with a text form takes.
        FieldSerializationPlan::ByValue { .. } => "text",
        FieldSerializationPlan::Style { .. } => match &field.schema {
            SchemaNode::Primitive {
                ty: PrimitiveType::String,
                format: Some(format),
                ..
            } if format == "binary" => "binary",
            SchemaNode::Object { .. } | SchemaNode::Tuple { .. } => "json",
            SchemaNode::Ref { .. }
            | SchemaNode::Primitive { .. }
            | SchemaNode::Finite { .. }
            | SchemaNode::Array { .. }
            | SchemaNode::AllOf { .. }
            | SchemaNode::OneOf { .. }
            | SchemaNode::AnyOf { .. }
            | SchemaNode::Any { .. }
            | SchemaNode::Never { .. }
            | SchemaNode::Unknown { .. } => "text",
        },
    }
}

fn media_payload(media: &PartMediaPlan) -> &'static str {
    match media.payloads.first() {
        Some(PayloadKind::Json) => "json",
        Some(PayloadKind::Text) => "text",
        Some(PayloadKind::Binary) | None => "binary",
    }
}

fn write_base_url(output: &mut String, plan: &BaseUrlPlan) {
    match plan {
        BaseUrlPlan::Runtime => output.push_str("{ kind: \"runtime\" }"),
        BaseUrlPlan::Literal { value } => {
            output.push_str("{ kind: \"literal\", value: ");
            output.push_str(&render_ts_string(value));
            output.push_str(" }");
        }
        BaseUrlPlan::Server { index, servers } => {
            output.push_str("{ kind: \"server\", index: ");
            output.push_str(&index.to_string());
            output.push_str(", servers: [");
            output.push_str(
                &servers
                    .iter()
                    .map(|server| {
                        format!(
                            "{{ url: {}, variables: [{}] }}",
                            render_ts_string(&server.url),
                            server
                                .variables
                                .iter()
                                .map(|(name, variable)| format!(
                                    "[{}, {}]",
                                    render_ts_string(name),
                                    render_ts_string(&variable.default)
                                ))
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", "),
            );
            output.push_str("] }");
        }
    }
}

fn write_fetch_defaults(output: &mut String, defaults: &FetchDefaults) {
    let mut fields = Vec::new();
    if let Some(value) = defaults.credentials {
        fields.push(format!(
            "credentials: {}",
            render_ts_string(match value {
                CredentialsMode::Omit => "omit",
                CredentialsMode::SameOrigin => "same-origin",
                CredentialsMode::Include => "include",
            })
        ));
    }
    if let Some(value) = defaults.cache {
        fields.push(format!(
            "cache: {}",
            render_ts_string(match value {
                CacheMode::Default => "default",
                CacheMode::NoStore => "no-store",
                CacheMode::Reload => "reload",
                CacheMode::NoCache => "no-cache",
                CacheMode::ForceCache => "force-cache",
                CacheMode::OnlyIfCached => "only-if-cached",
            })
        ));
    }
    if let Some(value) = defaults.redirect {
        fields.push(format!(
            "redirect: {}",
            render_ts_string(match value {
                RedirectMode::Follow => "follow",
                RedirectMode::Error => "error",
                RedirectMode::Manual => "manual",
            })
        ));
    }
    if let Some(value) = defaults.referrer_policy {
        fields.push(format!(
            "referrerPolicy: {}",
            render_ts_string(match value {
                ReferrerPolicyValue::NoReferrer => "no-referrer",
                ReferrerPolicyValue::NoReferrerWhenDowngrade => "no-referrer-when-downgrade",
                ReferrerPolicyValue::SameOrigin => "same-origin",
                ReferrerPolicyValue::Origin => "origin",
                ReferrerPolicyValue::StrictOrigin => "strict-origin",
                ReferrerPolicyValue::OriginWhenCrossOrigin => "origin-when-cross-origin",
                ReferrerPolicyValue::StrictOriginWhenCrossOrigin => {
                    "strict-origin-when-cross-origin"
                }
                ReferrerPolicyValue::UnsafeUrl => "unsafe-url",
            })
        ));
    }
    if let Some(value) = defaults.mode {
        fields.push(format!(
            "mode: {}",
            render_ts_string(match value {
                RequestModeValue::Cors => "cors",
                RequestModeValue::NoCors => "no-cors",
                RequestModeValue::SameOrigin => "same-origin",
            })
        ));
    }
    if let Some(value) = defaults.keepalive {
        fields.push(format!("keepalive: {value}"));
    }
    if fields.is_empty() {
        output.push_str("{}");
    } else {
        output.push_str("{ ");
        output.push_str(&fields.join(", "));
        output.push_str(" }");
    }
}

fn style_name(style: ParamStyle) -> &'static str {
    match style {
        ParamStyle::Form => "form",
        ParamStyle::Simple => "simple",
        ParamStyle::Label => "label",
        ParamStyle::Matrix => "matrix",
        ParamStyle::SpaceDelimited => "spaceDelimited",
        ParamStyle::PipeDelimited => "pipeDelimited",
        ParamStyle::DeepObject => "deepObject",
        ParamStyle::Cookie => "cookie",
    }
}

/// The binding a client operation module gives the transform kernel's `JSON.parse` reviver, which a response entry an int64 reaches carries in its descriptor.
/// The module declares its operation's function under the operation's name, which a derived name spells in ASCII letters and digits alone, so the kernel's own name could be taken (`operationId: losslessInt64Reviver`) and the import is bound under a `$` no derived name contains.
const LOSSLESS_INT64_REVIVER: &str = "$losslessInt64Reviver";
/// The import specifier binding the kernel's `losslessInt64Reviver` as [`LOSSLESS_INT64_REVIVER`].
const LOSSLESS_INT64_REVIVER_IMPORT: &str = "losslessInt64Reviver as $losslessInt64Reviver";

/// Whether one rendered response media entry carries `LOSSLESS_INT64_REVIVER`: a buffered JSON entry an int64 reaches, a stream whose per-item check revives (`EventCheck::lossless`), or a multipart entry decoded by name or by position where `hooked`, since a part of it takes a hook (`response_part_codecs`). A statically bodyless branch reads no body, so it carries none.
fn carries_lossless_reviver(
    model: &EmissionModel<'_>,
    response: &ResponsePlan,
    media: &ResponseMediaPlan,
    check: Option<&EventCheck>,
    hooked: bool,
) -> bool {
    if matches!(response.payload, PayloadDisposition::StaticBodyless) {
        return false;
    }
    if media.decoder.is_streaming() {
        return check.is_some_and(|check| check.lossless);
    }
    if media.multipart.is_some() {
        return hooked;
    }
    media.decoder == DecoderClass::Json
        && model
            .transform_facts()
            .reaches_kind(&media.schema, TransformKind::IntegerBigInt)
}

/// Whether the operation's descriptor renders `LOSSLESS_INT64_REVIVER` in any entry, so its module imports it.
fn renders_lossless_reviver(
    model: &EmissionModel<'_>,
    plan: &OperationPlan,
    event_checks: &[EventCheck],
    part_codecs: &[ResponsePartCodec<'_>],
) -> bool {
    plan.response_table
        .iter()
        .enumerate()
        .any(|(response_index, response)| {
            response
                .media
                .iter()
                .enumerate()
                .any(|(media_index, media)| {
                    let check = event_checks.iter().find(|check| {
                        check.response_index == response_index && check.media_index == media_index
                    });
                    let hooked = part_codecs.iter().any(|codec| {
                        codec.response_index == response_index && codec.media_index == media_index
                    });
                    carries_lossless_reviver(model, response, media, check, hooked)
                })
        })
}

/// The descriptor's decoder slot for one media entry: a tag string for the three built-in decoders,
/// and for multipart the decoder function itself alongside its plan. Shipping the function through
/// the descriptor rather than tagging it is what keeps the parser out of every other client — the
/// transport never names it, so nothing but a multipart operation module pulls it in.
fn render_response_decoder(
    media: &ResponseMediaPlan,
    check: Option<&EventCheck>,
    int64_reviver: Option<&str>,
    hooked: &[&ResponsePartCodec<'_>],
) -> String {
    // A streaming entry ships its reader the same way, and for the same reason: the transport never
    // names the SSE parser, so only an operation that declares one links it. `onEvent` is the
    // per-event validate-and-convert pipeline; it is null until a later step binds one, and the
    // runtime skips per-event checking when it is.
    let on_event = check.map_or("null", |check| check.function.as_str());
    if let Some(stream) = media.decoder.stream() {
        let rendered = match stream {
            StreamKind::Sse => format!("{{ sse: {SSE_DECODER}, onEvent: {on_event} }}"),
            StreamKind::Sequence(SequenceKind::SseJson) => {
                match check.and_then(|check| check.envelope.as_ref()) {
                    Some(envelope) => format!(
                        "{{ sse: {SSE_DECODER}, onEvent: {on_event}, onFrame: {} }}",
                        envelope.function
                    ),
                    None => format!("{{ sse: {SSE_DECODER}, onEvent: {on_event} }}"),
                }
            }
            StreamKind::Sequence(SequenceKind::SseText { .. }) => match &media.event_id {
                // The `id` decodes before the per-event pipeline, which checks and converts the event its schema describes.
                Some(id) => {
                    let literals = if id.literals.is_empty() {
                        String::new()
                    } else {
                        let rendered = id.literals.iter().map(|literal| render_ts_string(literal));
                        format!(", [{}]", rendered.collect::<Vec<_>>().join(", "))
                    };
                    format!(
                        "{{ sse: {SSE_DECODER}, onEvent: {SSE_EVENT_ID_DECODER}({on_event}, {}{literals}), data: \"text\" }}",
                        render_ts_string(id.scalar.as_str()),
                    )
                }
                None => format!("{{ sse: {SSE_DECODER}, onEvent: {on_event}, data: \"text\" }}"),
            },
            StreamKind::Sequence(kind @ (SequenceKind::JsonLines | SequenceKind::JsonSeq)) => {
                format!(
                    "{{ sequence: {SEQUENCE_DECODER}, framing: {}, onItem: {on_event} }}",
                    render_ts_string(kind.json_framing().unwrap_or_default())
                )
            }
            // A multipart stream always carries its stream plan: one whose item names no part is refused before emission.
            StreamKind::Sequence(SequenceKind::Multipart) => format!(
                "{{ multipartStream: {MULTIPART_STREAM_DECODER}, plan: {}, onItem: {on_event} }}",
                media
                    .multipart
                    .as_ref()
                    .map(|plan| render_response_plan(plan, &[]))
                    .unwrap_or_default()
            ),
            StreamKind::Raw => format!("{{ raw: {RAW_STREAM_READER} }}"),
        };
        // The reviver rides after every other member, so an entry that revives nothing renders as it always has.
        return match check.filter(|check| check.lossless) {
            Some(_) => format!(
                "{}, lossless: {LOSSLESS_INT64_REVIVER} }}",
                rendered.strip_suffix(" }").unwrap_or(&rendered)
            ),
            None => rendered,
        };
    }
    if let Some(reviver) = int64_reviver {
        return format!("{{ lossless: {LOSSLESS_INT64_REVIVER}, revive: {reviver} }}");
    }
    match &media.multipart {
        // A multipart stream is a streaming entry, whose reader is returned above.
        None | Some(MultipartResponsePlan::Stream { .. }) => {
            render_ts_string(decoder_name(media.decoder))
        }
        // The reviver rides after the plan only where a part takes a hook, so an entry that hooks nothing renders as it always has.
        Some(plan @ MultipartResponsePlan::Positional(_)) => format!(
            "{{ decodeParts: {POSITIONAL_RESPONSE_DECODER}, plan: {}{} }}",
            render_response_plan(plan, hooked),
            lossless_member(hooked)
        ),
        Some(plan @ MultipartResponsePlan::Named(_)) => format!(
            "{{ decode: {MULTIPART_RESPONSE_DECODER}, plan: {}{} }}",
            render_response_plan(plan, hooked),
            lossless_member(hooked)
        ),
    }
}

/// The `lossless` member of a multipart decoder whose parts take a hook, or nothing.
fn lossless_member(hooked: &[&ResponsePartCodec<'_>]) -> String {
    if hooked.is_empty() {
        String::new()
    } else {
        format!(", lossless: {LOSSLESS_INT64_REVIVER}")
    }
}

/// The plan literal a multipart response decoder takes, the one a nested part's `nested` member carries too; a part `hooked` lists ends with the `hook` its check is.
fn render_response_plan(plan: &MultipartResponsePlan, hooked: &[&ResponsePartCodec<'_>]) -> String {
    match plan {
        MultipartResponsePlan::Named(plan) => {
            let parts = plan
                .parts
                .iter()
                .map(|part| {
                    format!(
                        "{{ name: {}, {} }}",
                        render_ts_string(&part.name),
                        render_multipart_shape(&part.shape, hooked)
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "{{ parts: [{parts}], additional: {{ {} }} }}",
                render_multipart_shape(&plan.additional, hooked)
            )
        }
        MultipartResponsePlan::Positional(plan) => format!(
            "{{ prefix: [{}], rest: {}, required: {} }}",
            plan.prefix
                .iter()
                .map(|part| render_positional_part_plan(part, hooked))
                .collect::<Vec<_>>()
                .join(", "),
            plan.rest.as_ref().map_or_else(
                || "null".to_owned(),
                |part| render_positional_part_plan(part, hooked)
            ),
            plan.required
        ),
        MultipartResponsePlan::Stream { slot, limit, .. } => format!(
            "{{ slot: {}, limit: {limit} }}",
            render_positional_part_plan(slot, &[])
        ),
    }
}

/// The `PositionalResponsePartPlan` literal one part decoded by position or streamed is decoded under.
fn render_positional_part_plan(
    part: &PositionalResponsePart,
    hooked: &[&ResponsePartCodec<'_>],
) -> String {
    let mut output = String::new();
    write_part_naming(&mut output, &part.naming);
    output.push_str(", payload: ");
    output.push_str(&render_response_content(&part.shape, hooked));
    write_part_headers(&mut output, &part.headers);
    write_part_hook(&mut output, &part.shape, hooked);
    output.push_str(" }");
    output
}

fn render_multipart_shape(
    shape: &MultipartResponseShape,
    hooked: &[&ResponsePartCodec<'_>],
) -> String {
    let mut output = format!(
        "payload: {}, repeated: {}",
        render_response_content(shape, hooked),
        if shape.repeated { "true" } else { "false" }
    );
    write_part_hook(&mut output, shape, hooked);
    output
}

/// The `hook` member of the very part one of `hooked` was planned for.
fn write_part_hook(
    output: &mut String,
    shape: &MultipartResponseShape,
    hooked: &[&ResponsePartCodec<'_>],
) {
    if let Some(codec) = hooked.iter().find(|codec| std::ptr::eq(codec.shape, shape)) {
        output.push_str(", hook: ");
        output.push_str(&codec.check());
    }
}

/// Whether a part decoded by the media it arrives under lists a byte media beside its text ones, which only a part constraining nothing does, so it decodes each listed media to its own type and an unlisted one to its raw bytes.
fn mixes_bytes(shape: &MultipartResponseShape) -> bool {
    shape
        .selected
        .iter()
        .any(|(_, payload)| *payload == PayloadKind::Binary)
}

/// A part's `payload` value, followed by its `nested` plan for a nested multipart part.
/// A part decoded by the media it arrives under follows its `payload` with the admitted media and the payload each decodes to, and a part carrying a number or a boolean as text ends with its `scalar` kind and the string literals it keeps as strings.
fn render_response_content(
    shape: &MultipartResponseShape,
    hooked: &[&ResponsePartCodec<'_>],
) -> String {
    let mut content = match &shape.nested {
        None if shape.payload == MultipartResponsePayload::Selected => format!(
            "{}, admitted: [{}], payloads: [{}]",
            render_ts_string(shape.payload.as_str()),
            shape
                .selected
                .iter()
                .map(|(media, _)| render_ts_string(media))
                .collect::<Vec<_>>()
                .join(", "),
            shape
                .selected
                .iter()
                .map(|(_, payload)| render_ts_string(payload.as_str()))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        None => render_ts_string(shape.payload.as_str()),
        Some(plan) => format!(
            "\"multipart\", nested: {}",
            render_response_plan(plan, hooked)
        ),
    };
    crate::emit::push_part_scalar(&mut content, shape.scalar, &shape.scalar_literals);
    content
}

fn decoder_name(decoder: DecoderClass) -> &'static str {
    match decoder {
        DecoderClass::Json => "json",
        DecoderClass::Text => "text",
        DecoderClass::Binary => "binary",
        DecoderClass::Streaming(_)
        | DecoderClass::Xml
        | DecoderClass::Multipart
        | DecoderClass::MultipartPositional
        | DecoderClass::MultipartUnnamed => {
            unreachable!(
                "multipart entries carry a plan, and undecodable media are diagnosed before emission"
            )
        }
    }
}

/// The `serialize.ts` region holding the multipart response decoder, and the name it exports.
const MULTIPART_RESPONSE_REGION: &str = "multipart-response";
const MULTIPART_RESPONSE_DECODER: &str = "decodeMultipartResponse";
const POSITIONAL_RESPONSE_DECODER: &str = "decodePositionalMultipartResponse";
/// The OpenAPI 3.2 multipart stream decoder, which builds on `multipart-response` and `stream-raw`.
const MULTIPART_STREAM_REGION: &str = "multipart-stream";
const MULTIPART_STREAM_DECODER: &str = "decodeMultipartStream";
/// The OpenAPI 3.2 multipart stream encoder, which frames each part with the force-included `multipart` region's functions.
const MULTIPART_STREAM_ENCODE_REGION: &str = "multipart-stream-encode";

/// The two streaming regions and their exports. `sse-decode` builds on `stream-raw`'s saturating
/// progress counter, so selecting the first always selects the second; a raw-only client selects
/// `stream-raw` alone and never carries the event parser.
const SSE_DECODE_REGION: &str = "sse-decode";
const SSE_DECODER: &str = "decodeSseStream";
/// The `sse-decode` export that decodes a text-data event's `id` by the scalar its item schema types it as, wrapped around the event's pipeline.
const SSE_EVENT_ID_DECODER: &str = "decodeSseEventId";
/// The OpenAPI 3.2 JSON Lines and JSON text sequence decoder, which builds on `stream-raw` exactly as the event parser does.
const SEQUENCE_DECODE_REGION: &str = "sequence-decode";
const SEQUENCE_DECODER: &str = "decodeJsonSequence";
/// The frame encoder is the caller's half of a streaming request body: the input is a byte stream,
/// and this is what turns typed events into one. It is emitted for the operations that document
/// that pairing and for no others — the generated module never imports it, the caller does.
const SSE_ENCODE_REGION: &str = "sse-encode";
const SEQUENCE_ENCODE_REGION: &str = "sequence-encode";
const RAW_STREAM_REGION: &str = "stream-raw";
const RAW_STREAM_READER: &str = "readRawStream";

fn response_decodes_multipart(response: &ResponsePlan) -> bool {
    matches!(response.payload, PayloadDisposition::Payload)
        && response.media.iter().any(|media| media.multipart.is_some())
}

/// Whether a branch actually creates a stream handle of a family the predicate admits.
/// A statically bodyless branch never does, however its media is declared — the type says `undefined` because that is what the runtime delivers — so it must not drag the streaming regions in either.
fn response_streams(response: &ResponsePlan, family: fn(StreamKind) -> bool) -> bool {
    matches!(response.payload, PayloadDisposition::Payload)
        && response
            .media
            .iter()
            .any(|media| media.decoder.stream().is_some_and(family))
}

/// The reader family one streaming decoder ships: the event parser, the JSON sequence decoder, or the raw byte reader.
#[derive(Clone, Copy, Eq, PartialEq)]
enum StreamReader {
    Sse,
    Sequence,
    MultipartStream,
    Raw,
}

fn stream_reader(kind: StreamKind) -> StreamReader {
    match kind {
        StreamKind::Sse
        | StreamKind::Sequence(SequenceKind::SseJson | SequenceKind::SseText { .. }) => {
            StreamReader::Sse
        }
        StreamKind::Sequence(SequenceKind::JsonLines | SequenceKind::JsonSeq) => {
            StreamReader::Sequence
        }
        StreamKind::Sequence(SequenceKind::Multipart) => StreamReader::MultipartStream,
        StreamKind::Raw => StreamReader::Raw,
    }
}

/// Whether any arm of this body sends an OpenAPI 3.0/3.1 `text/event-stream`, whose frame encoder the caller composes itself. Checked arm by arm, because a caller
/// picking that arm out of several needs the encoder just as much as one with no choice.
fn body_sends_event_stream(plan: &BodyPlan) -> bool {
    match plan {
        BodyPlan::TopLevelStream {
            media, items: None, ..
        } => media_essence(media) == "text/event-stream",
        BodyPlan::ContentTypeDiscriminated { arms, .. } => {
            arms.iter().any(|arm| body_sends_event_stream(&arm.plan))
        }
        BodyPlan::Json { .. }
        | BodyPlan::TopLevelText { .. }
        | BodyPlan::TopLevelBinary { .. }
        | BodyPlan::TopLevelStream { items: Some(_), .. }
        | BodyPlan::Sequence { .. }
        | BodyPlan::FormUrlencoded { .. }
        | BodyPlan::Multipart { .. }
        | BodyPlan::PositionalMultipart { .. }
        | BodyPlan::MultipartSequence { .. } => false,
    }
}

/// The `serialize.ts` region and export that frame one OpenAPI 3.2 sequential request body's items. Unlike the caller-composed encoder above, the operation module imports this one, because `iterableBody` calls it.
fn sequence_encoder(kind: SequenceKind) -> (&'static str, &'static str) {
    match kind {
        SequenceKind::JsonLines => (SEQUENCE_ENCODE_REGION, "encodeJsonLines"),
        SequenceKind::JsonSeq => (SEQUENCE_ENCODE_REGION, "encodeJsonSeq"),
        SequenceKind::Multipart => (MULTIPART_STREAM_ENCODE_REGION, "encodeMultipartStream"),
        SequenceKind::SseJson => (SSE_ENCODE_REGION, "encodeSseEvents"),
        SequenceKind::SseText { .. } => (SSE_ENCODE_REGION, "encodeSseTextEvents"),
    }
}

fn plan_decodes_sse(plan: &OperationPlan) -> bool {
    plan.response_table
        .iter()
        .any(|response| response_streams(response, |kind| stream_reader(kind) == StreamReader::Sse))
}

/// Whether a branch that creates an event stream handle decodes its events' `id` (`ResponseMediaPlan::event_id`).
fn plan_decodes_event_id(plan: &OperationPlan) -> bool {
    plan.response_table.iter().any(|response| {
        matches!(response.payload, PayloadDisposition::Payload)
            && response.media.iter().any(|media| media.event_id.is_some())
    })
}

fn plan_decodes_multipart_stream(plan: &OperationPlan) -> bool {
    plan.response_table.iter().any(|response| {
        response_streams(response, |kind| {
            stream_reader(kind) == StreamReader::MultipartStream
        })
    })
}

fn plan_decodes_sequence(plan: &OperationPlan) -> bool {
    plan.response_table.iter().any(|response| {
        response_streams(response, |kind| {
            stream_reader(kind) == StreamReader::Sequence
        })
    })
}

fn plan_reads_raw_stream(plan: &OperationPlan) -> bool {
    plan.response_table
        .iter()
        .any(|response| response_streams(response, |kind| stream_reader(kind) == StreamReader::Raw))
}

/// Whether a response branch renders its payload type in the operation module instead of reading
/// the types artifact's status-wide alias. Content-type-discriminated branches always do (one arm
/// per media entry); a multipart branch does because the decoded object type is a client-side
/// notion the types artifact does not render — the same split multipart *request* bodies already
/// take, where the types artifact says `unknown` and `render_form_input` owns the real shape.
pub(super) fn renders_payload_inline(response: &ResponsePlan) -> bool {
    response.content_type_discriminated || response_decodes_multipart(response)
}

fn helper_export_name(helper: HelperId) -> &'static str {
    match helper {
        HelperId::PathSimple => "serializePathSimple",
        HelperId::PathSimpleExplode => "serializePathSimpleExplode",
        HelperId::PathLabel => "serializePathLabel",
        HelperId::PathLabelExplode => "serializePathLabelExplode",
        HelperId::PathMatrix => "serializePathMatrix",
        HelperId::PathMatrixExplode => "serializePathMatrixExplode",
        HelperId::QueryForm => "serializeQueryForm",
        HelperId::QueryFormExplode => "serializeQueryFormExplode",
        HelperId::QuerySpaceDelimited => "serializeQuerySpaceDelimited",
        HelperId::QuerySpaceDelimitedObject => "serializeQuerySpaceDelimitedObject",
        HelperId::QueryPipeDelimited => "serializeQueryPipeDelimited",
        HelperId::QueryPipeDelimitedObject => "serializeQueryPipeDelimitedObject",
        HelperId::QueryDeepObject => "serializeQueryDeepObject",
        HelperId::QueryDeepObjectExtended => "serializeQueryDeepObjectExtended",
        HelperId::HeaderSimple => "serializeHeaderSimple",
        HelperId::HeaderSimpleExplode => "serializeHeaderSimpleExplode",
        HelperId::ContentJsonPath => "serializeContentJsonPath",
        HelperId::ContentJsonQuery => "serializeContentJsonQuery",
        HelperId::ContentJsonHeader => "serializeContentJsonHeader",
        HelperId::CookieForm => "serializeCookieForm",
        HelperId::CookieStyle => "serializeCookieStyle",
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
        FieldWrapperPlan, PayloadKind, ResponseMediaPlan, build_client_model,
    };
    use crate::config::{ResolvedConfig, load_single_from_json};
    use crate::diag::{Diagnostic, DiagnosticSink, Severity};
    use crate::emit::emit_artifacts;
    use crate::ir::{
        AdditionalProperties, SchemaMeta, SchemaRef, ServerEntry, ServerVariable, SourceRef,
    };
    use crate::loader::load_graph;
    use crate::parse::parse;
    use crate::semantic::{Analyzed, analyze};

    fn analyzed(document: &Value) -> (TempDir, Analyzed, ResolvedConfig, Vec<(String, [u8; 32])>) {
        analyzed_with_aggregate(document, false)
    }

    fn analyzed_with_aggregate(
        document: &Value,
        aggregate: bool,
    ) -> (TempDir, Analyzed, ResolvedConfig, Vec<(String, [u8; 32])>) {
        analyzed_with_options(document, aggregate, false)
    }

    fn analyzed_with_options(
        document: &Value,
        aggregate: bool,
        documentation_enabled: bool,
    ) -> (TempDir, Analyzed, ResolvedConfig, Vec<(String, [u8; 32])>) {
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
            "artifacts": { "types": true, "client": true },
            "client": {
                "authEnforcement": "types",
                "aggregate": aggregate,
                "baseUrl": { "source": "literal", "value": "https://api.example.test/v1" }
            },
            "validation": { "engine": "off", "unchecked": "allow" },
            "documentation": { "enabled": documentation_enabled }
        });
        let config = load_single_from_json(
            &temp.path().join("oasts.json"),
            &serde_json::to_vec(&config).expect("config JSON"),
        )
        .expect("resolved config");
        let mut sink = DiagnosticSink::new();
        let graph = load_graph(&config, &mut InputRecorder::off(), &mut sink).expect("graph");
        let source_tuples = graph.source_tuples();
        let ir = parse(&graph, &mut sink).expect("IR");
        let analyzed = analyze(ir, &config, &mut sink);
        assert!(!sink.has_errors(), "{:#?}", sink.as_slice());
        (temp, analyzed, config, source_tuples)
    }

    fn emit_operation(document: Value, suffix: &str) -> (String, Vec<Diagnostic>) {
        emit_operation_with_documentation(document, suffix, false)
    }

    fn emit_operation_with_documentation(
        document: Value,
        suffix: &str,
        documentation_enabled: bool,
    ) -> (String, Vec<Diagnostic>) {
        let (_temp, analyzed, config, _source_tuples) =
            analyzed_with_options(&document, false, documentation_enabled);
        let mut sink = DiagnosticSink::new();
        let client = build_client_model(&analyzed, &config, &mut sink);
        let mut registrar = Registrar::new(&mut sink);
        let model = EmissionModel::new(&analyzed, &config, "digest".to_owned(), &mut registrar);
        let files = emit_client_from_model(&model, &mut registrar, &client);
        drop(model);
        let content = files
            .iter()
            .find(|file| file.relative_path == format!("client/operations/{suffix}.ts"))
            .expect("operation file")
            .content
            .clone();
        (content, sink.into_sorted_vec())
    }

    /// The same emission under a configured `dateTime: date` representation, which is the only way
    /// to make any position reach the transform layer.
    fn emit_transforming_operation(document: Value, suffix: &str) -> (String, Vec<Diagnostic>) {
        let (files, diagnostics) = emit_transforming_files(document, false);
        let content = files
            .into_iter()
            .find(|file| file.relative_path == format!("client/operations/{suffix}.ts"))
            .expect("operation file")
            .content;
        (content, diagnostics)
    }

    /// Every client file the transforming emission writes, with response validation on or off. The
    /// two per-event halves are independent switches, so a test that means to observe one wrapper
    /// carrying both has to turn the other on.
    fn emit_transforming_files(
        document: Value,
        validate: bool,
    ) -> (Vec<GeneratedFile>, Vec<Diagnostic>) {
        emit_files_with_types(document, validate, json!({ "dateTime": "date" }))
    }

    fn emit_files_with_types(
        document: Value,
        validate: bool,
        types: Value,
    ) -> (Vec<GeneratedFile>, Vec<Diagnostic>) {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::write(
            temp.path().join("openapi.json"),
            serde_json::to_vec_pretty(&document).expect("document JSON"),
        )
        .expect("document");
        let config = json!({
            "schemaVersion": 1,
            "input": { "path": "openapi.json" },
            "output": "generated",
            "artifacts": { "types": true, "client": true, "validators": validate },
            "client": {
                "authEnforcement": "types",
                "baseUrl": { "source": "literal", "value": "https://api.example.test/v1" }
            },
            "types": types,
            "validation": if validate {
                json!({ "engine": "generated", "request": true, "response": true, "unchecked": "allow" })
            } else {
                json!({ "engine": "off", "unchecked": "allow" })
            }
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
        let client = build_client_model(&analyzed, &config, &mut sink);
        let mut registrar = Registrar::new(&mut sink);
        let model = EmissionModel::new(&analyzed, &config, "digest".to_owned(), &mut registrar);
        let files = emit_client_from_model(&model, &mut registrar, &client);
        drop(model);
        (files, sink.into_sorted_vec())
    }

    /// One operation returning a component whose only property converts.
    fn transforming_response_document() -> Value {
        json!({
            "openapi": "3.1.0",
            "info": { "title": "T", "version": "1.0.0" },
            "paths": {
                "/events": {
                    "get": {
                        "operationId": "readEvent",
                        "responses": {
                            "200": {
                                "description": "ok",
                                "content": {
                                    "application/json": {
                                        "schema": { "$ref": "#/components/schemas/Event" }
                                    }
                                }
                            }
                        }
                    }
                }
            },
            "components": {
                "schemas": {
                    "Event": {
                        "type": "object",
                        "required": ["at"],
                        "properties": { "at": { "type": "string", "format": "date-time" } }
                    }
                }
            }
        })
    }

    fn transforming_int64_document() -> Value {
        json!({
            "openapi": "3.1.0",
            "info": { "title": "T", "version": "1.0.0" },
            "paths": {
                "/counters": {
                    "get": {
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
                                    },
                                    "text/plain": { "schema": { "type": "string" } }
                                }
                            }
                        }
                    }
                }
            }
        })
    }

    #[test]
    fn the_descriptor_sends_a_fixed_method_uppercased_and_an_additional_one_verbatim() {
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "Methods", "version": "1.0.0" },
            "servers": [{ "url": "https://api.example.test" }],
            "paths": {
                "/items": {
                    "query": {
                        "operationId": "searchItems",
                        "responses": { "204": { "description": "ok" } }
                    },
                    "additionalOperations": {
                        "purge": {
                            "operationId": "purgeItems",
                            "responses": { "204": { "description": "ok" } }
                        }
                    }
                }
            }
        });
        let (files, diagnostics) = emit_files_with_types(document, false, json!({}));
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        for (file, method) in [("searchitems", "QUERY"), ("purgeitems", "purge")] {
            let module = &files
                .iter()
                .find(|file_entry| {
                    file_entry.relative_path == format!("client/operations/{file}.ts")
                })
                .expect("operation module")
                .content;
            assert!(
                module.contains(&format!("  method: \"{method}\",\n")),
                "{module}"
            );
        }
    }

    #[test]
    fn only_an_int64_bigint_response_marks_its_json_decoder_lossless() {
        let (files, diagnostics) = emit_files_with_types(
            transforming_int64_document(),
            false,
            json!({ "integer": "bigint" }),
        );
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let bigint = operation_file(&files, "readcounter");
        assert!(
            bigint.contains("media: [[\"application/json\", { lossless: $losslessInt64Reviver, revive: reviveReadCounterResponse200ApplicationJson }], [\"text/plain\", \"text\"]], hasContentTypeDiscriminant: true"),
            "{bigint}"
        );
        assert!(
            bigint.contains("import { losslessInt64Reviver as $losslessInt64Reviver } from \"../transform/runtime.js\";\n"),
            "{bigint}"
        );

        let (date, diagnostics) =
            emit_transforming_operation(transforming_response_document(), "readevent");
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert!(
            date.contains("media: [[\"application/json\", \"json\"]]"),
            "{date}"
        );
        assert!(!date.contains("losslessInt64Reviver"), "{date}");
    }

    #[test]
    fn an_operation_named_like_the_reviver_keeps_its_name_beside_the_reviver_binding() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "T", "version": "1.0.0" },
            "paths": { "/a": { "get": {
                "operationId": "losslessInt64Reviver",
                "responses": { "200": {
                    "description": "ok",
                    "content": { "application/json": { "schema": {
                        "type": "object",
                        "properties": { "id": { "type": "integer", "format": "int64" } }
                    } } }
                } }
            } } }
        });
        let (files, diagnostics) =
            emit_files_with_types(document, false, json!({ "integer": "bigint" }));
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let module = operation_file(&files, "losslessint64reviver");
        for expected in [
            "import { losslessInt64Reviver as $losslessInt64Reviver } from \"../transform/runtime.js\";\n",
            "export async function losslessInt64Reviver<S extends string = never>(",
            "media: [[\"application/json\", { lossless: $losslessInt64Reviver, revive: reviveLosslessInt64ReviverResponse200 }]]",
        ] {
            assert!(module.contains(expected), "{expected}\n{module}");
        }
    }

    #[test]
    fn a_bodyless_int64_json_response_does_not_bind_a_reviver() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "T", "version": "1.0.0" },
            "paths": {
                "/counters": {
                    "get": {
                        "operationId": "readCounter",
                        "responses": {
                            "204": {
                                "description": "empty",
                                "content": {
                                    "application/json": {
                                        "schema": { "type": "integer", "format": "int64" }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        });
        let (files, diagnostics) =
            emit_files_with_types(document, false, json!({ "integer": "bigint" }));
        assert_eq!(
            diagnostics
                .iter()
                .map(|diagnostic| diagnostic.code)
                .collect::<Vec<_>>(),
            ["OASTS5204"]
        );
        let operation = operation_file(&files, "readcounter");
        assert!(
            operation.contains(
                "bodyless: true, media: [[\"application/json\", \"json\"]], hasContentTypeDiscriminant: false"
            ),
            "{operation}"
        );
        assert!(!operation.contains("losslessInt64Reviver"), "{operation}");
    }

    fn int64_stream_document() -> Value {
        let counter = json!({
            "type": "object",
            "required": ["n", "x"],
            "properties": {
                "n": { "type": "integer", "format": "int64" },
                "x": { "type": "number" }
            }
        });
        let get = |operation_id: &str, media: &str, content: Value| {
            json!({ "get": {
                "operationId": operation_id,
                "responses": { "200": { "description": "ok", "content": { media: content } } }
            } })
        };
        json!({
            "openapi": "3.2.0",
            "info": { "title": "T", "version": "1.0.0" },
            "paths": {
                "/feed": get("watchFeed", "application/jsonl", json!({ "itemSchema": counter })),
                "/notices": get("watchNotices", "application/json-seq", json!({ "itemSchema": counter })),
                "/events": get("watchEvents", "text/event-stream", json!({ "itemSchema": {
                    "type": "object",
                    "properties": { "data": {
                        "type": "string",
                        "contentMediaType": "application/json",
                        "contentSchema": counter
                    } }
                } })),
                "/parts": get("readParts", "multipart/mixed", json!({
                    "itemSchema": counter,
                    "itemEncoding": { "contentType": "application/json" }
                })),
                "/labels": get("watchLabels", "application/jsonl", json!({
                    "itemSchema": { "type": "object", "properties": { "label": { "type": "string" } } }
                }))
            }
        })
    }

    #[test]
    fn an_int64_stream_entry_carries_the_reviver_and_its_check_revives_first() {
        let (files, diagnostics) = emit_files_with_types(
            int64_stream_document(),
            false,
            json!({ "integer": "bigint" }),
        );
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        for (file, pair, entry) in [
            (
                "watchfeed",
                "WatchFeedResponse200Item",
                "{ sequence: decodeJsonSequence, framing: \"json-lines\", onItem: checkWatchFeedResponse200Item, lossless: $losslessInt64Reviver }",
            ),
            (
                "watchnotices",
                "WatchNoticesResponse200Item",
                "{ sequence: decodeJsonSequence, framing: \"json-seq\", onItem: checkWatchNoticesResponse200Item, lossless: $losslessInt64Reviver }",
            ),
            (
                "watchevents",
                "WatchEventsResponse200Event",
                "{ sse: decodeSseStream, onEvent: checkWatchEventsResponse200Event, lossless: $losslessInt64Reviver }",
            ),
            (
                "readparts",
                "ReadPartsResponse200Part",
                "{ multipartStream: decodeMultipartStream, plan: { slot: { naming: { kind: \"unnamed\" }, payload: \"json\" }, limit: 67108864 }, onItem: checkReadPartsResponse200Part, lossless: $losslessInt64Reviver }",
            ),
        ] {
            let module = operation_file(&files, file);
            assert!(module.contains(entry), "{file}: {module}");
            assert!(
                module.contains(&format!(
                    "function check{pair}(data: {pair}Wire, lossless: unknown): unknown {{\n  const revived = revive{pair}(data, lossless);\n  return decode{pair}(revived);\n}}\n"
                )),
                "{file}: {module}"
            );
            assert!(
                module.contains(&format!(
                    "import {{ decode{pair}, revive{pair} }} from \"../transform/operations/{file}.js\";\nimport {{ losslessInt64Reviver as $losslessInt64Reviver }} from \"../transform/runtime.js\";\n"
                )),
                "{file}: {module}"
            );
        }
        // A stream no int64 reaches converts nothing, so it binds no check and carries no reviver.
        let labels = operation_file(&files, "watchlabels");
        assert!(
            labels.contains(
                "{ sequence: decodeJsonSequence, framing: \"json-lines\", onItem: null }"
            ),
            "{labels}"
        );
        assert!(!labels.contains("losslessInt64Reviver"), "{labels}");
    }

    #[test]
    fn a_part_stream_whose_slot_is_never_json_parsed_carries_no_reviver() {
        let int64 = json!({ "type": "integer", "format": "int64" });
        let parts = |operation_id: &str, content_type: &str| {
            json!({ "get": {
                "operationId": operation_id,
                "responses": { "200": { "description": "ok", "content": { "multipart/mixed": {
                    "itemSchema": int64,
                    "itemEncoding": { "contentType": content_type }
                } } } }
            } })
        };
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "T", "version": "1.0.0" },
            "paths": {
                "/text": parts("readText", "text/plain"),
                "/selected": parts("readSelected", "application/json, text/plain"),
                "/json": parts("readJson", "application/json")
            }
        });
        let (files, diagnostics) =
            emit_files_with_types(document, false, json!({ "integer": "bigint" }));
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        // A text part's value is its decoded value, so its check only decodes.
        let text = operation_file(&files, "readtext");
        for expected in [
            "import { decodeReadTextResponse200Part } from \"../transform/operations/readtext.js\";\n\n",
            "function checkReadTextResponse200Part(data: ReadTextResponse200PartWire): unknown {\n  return decodeReadTextResponse200Part(data);\n}\n",
            "{ multipartStream: decodeMultipartStream, plan: { slot: { naming: { kind: \"unnamed\" }, payload: \"text\", scalar: \"int64\" }, limit: 67108864 }, onItem: checkReadTextResponse200Part }",
        ] {
            assert!(text.contains(expected), "{expected}\n{text}");
        }
        assert!(!text.contains("losslessInt64Reviver"), "{text}");
        // A slot that may arrive as JSON is parsed again with the reviver, and its check revives first.
        for (file, pair) in [
            ("readselected", "ReadSelectedResponse200Part"),
            ("readjson", "ReadJsonResponse200Part"),
        ] {
            let module = operation_file(&files, file);
            for expected in [
                format!("onItem: check{pair}, lossless: $losslessInt64Reviver }}"),
                format!(
                    "function check{pair}(data: {pair}Wire, lossless: unknown): unknown {{\n  const revived = revive{pair}(data, lossless);\n  return decode{pair}(revived);\n}}\n"
                ),
            ] {
                assert!(module.contains(&expected), "{expected}\n{module}");
            }
        }
    }

    #[test]
    fn a_validated_int64_stream_check_validates_the_revived_item() {
        let (files, diagnostics) = emit_files_with_types(
            int64_stream_document(),
            true,
            json!({ "integer": "bigint" }),
        );
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let feed = operation_file(&files, "watchfeed");
        assert!(
            feed.contains(
                "function checkWatchFeedResponse200Item(data: WatchFeedResponse200ItemWire, lossless: unknown): unknown {\n  const revived = reviveWatchFeedResponse200Item(data, lossless);\n  const eventIssues: Issue[] = [];\n  validateWatchFeedResponse200(revived, [], eventIssues);\n  if (eventIssues.length > 0) {\n    throw eventIssues;\n  }\n  return decodeWatchFeedResponse200Item(revived);\n}\n"
            ),
            "{feed}"
        );
        // A validated stream that converts nothing still checks the item as it was parsed.
        let labels = operation_file(&files, "watchlabels");
        assert!(
            labels.contains(
                "function checkWatchLabelsResponse200Item(data: unknown): unknown {\n  const eventIssues: Issue[] = [];\n  validateWatchLabelsResponse200(data, [], eventIssues);\n"
            ),
            "{labels}"
        );
        assert!(!labels.contains("losslessInt64Reviver"), "{labels}");
    }

    #[test]
    fn a_converting_response_decodes_after_execute() {
        let (content, _) =
            emit_transforming_operation(transforming_response_document(), "readevent");

        assert!(
            content.contains(
                "import { decodeReadEventResponse200 } from \"../transform/operations/readevent.js\";\n"
            ),
            "the operation module should import its response decoder: {content}"
        );
        assert!(
            content.contains(
                "  const result = await execute<ReadEventResultWire>(transport, descriptor, input, args[0]);\n"
            ),
            "execute should be typed on the pre-conversion surface: {content}"
        );
        assert!(
            content.contains(
                "      return { ...result, data: decodeReadEventResponse200(result.data) };\n"
            ),
            "the success arm should convert its payload: {content}"
        );
        assert!(
            content.contains(
                "        return { outcome: \"response-transform\", ok: false, match: result.outcome, status: result.status, error, meta: result.meta };\n"
            ),
            "a rejected decode should surface as a response-transform arm: {content}"
        );
    }

    #[test]
    fn a_converting_request_encodes_before_execute() {
        let mut document = transforming_response_document();
        document["paths"]["/events"]["get"]["parameters"] = json!([{
            "name": "since",
            "in": "query",
            "required": true,
            "schema": { "type": "string", "format": "date-time" }
        }]);
        let (content, _) = emit_transforming_operation(document, "readevent");

        assert!(
            content.contains(
                "import { decodeReadEventResponse200, encodeReadEventInput } from \"../transform/operations/readevent.js\";\n"
            ),
            "the operation module should import its input encoder: {content}"
        );
        assert!(
            content.contains("export type ReadEventInputWire = {"),
            "the pre-serialization input surface should be declared: {content}"
        );
        let encode = content
            .find("encodeReadEventInput(input)")
            .expect("the input encoder should be called");
        let execute = content
            .find("await execute<ReadEventResultWire>")
            .expect("execute should still be called");
        assert!(
            encode < execute,
            "the input must be encoded before execute serializes it: {content}"
        );
        assert!(
            content
                .contains("      return { outcome: \"request-transform\", ok: false, error };\n"),
            "a rejected encode should surface as a request-transform arm: {content}"
        );
        assert!(
            content.contains(
                "  const result = await execute<ReadEventResultWire>(transport, descriptor, wire, args[0]);\n"
            ),
            "execute should receive the encoded input, not the caller's: {content}"
        );
    }

    #[test]
    fn a_non_json_response_binds_no_codec() {
        // `text/plain` stays a string on both surfaces, so the types artifact declares no wire twin
        // and the transform artifact emits no decoder — binding one here would import two symbols
        // that were never emitted.
        let (content, _) = emit_transforming_operation(
            json!({
                "openapi": "3.1.0",
                "info": { "title": "T", "version": "1.0.0" },
                "paths": {
                    "/events": {
                        "post": {
                            "operationId": "readEvent",
                            "responses": {
                                "200": {
                                    "description": "ok",
                                    "content": {
                                        "text/plain": {
                                            "schema": { "type": "string", "format": "date-time" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }),
            "readevent",
        );

        assert!(!content.contains("../transform/operations/"), "{content}");
        assert!(!content.contains("ResultWire"), "{content}");
    }

    /// The showcase document's shape, with the response table swapped in per test.
    fn transforming_document(responses: Value) -> Value {
        let operation = json!({ "operationId": "readEvent", "responses": responses });
        json!({
            "openapi": "3.1.0",
            "info": { "title": "T", "version": "1.0.0" },
            "paths": { "/events": { "post": operation } },
            "components": {
                "schemas": {
                    "Event": {
                        "type": "object",
                        "required": ["at"],
                        "properties": { "at": { "type": "string", "format": "date-time" } }
                    }
                }
            }
        })
    }

    fn json_event_response(description: &str) -> Value {
        json!({
            "description": description,
            "content": {
                "application/json": { "schema": { "$ref": "#/components/schemas/Event" } }
            }
        })
    }

    #[test]
    fn a_converting_error_branch_decodes_the_error_field() {
        let (content, _) = emit_transforming_operation(
            transforming_document(json!({ "404": json_event_response("gone") })),
            "readevent",
        );

        assert!(
            content.contains(
                "      return { ...result, error: decodeReadEventResponse404(result.error) };\n"
            ),
            "an error branch converts the error field, not data: {content}"
        );
    }

    #[test]
    fn a_converting_default_branch_decodes_whichever_field_carries_the_body() {
        let (content, _) = emit_transforming_operation(
            transforming_document(json!({ "default": json_event_response("any") })),
            "readevent",
        );

        // `default` spans both outcomes, so the field is chosen at runtime rather than at emit time.
        assert!(
            content.contains("      return result.ok\n")
                && content.contains(
                    "        ? { ...result, data: decodeReadEventResponseDefault(result.data) }\n"
                )
                && content.contains(
                    "        : { ...result, error: decodeReadEventResponseDefault(result.error) };\n"
                ),
            "{content}"
        );
    }

    fn tsdoc_blocks(source: &str) -> String {
        let mut blocks = Vec::new();
        let mut rest = source;
        while let Some((_, after_start)) = rest.split_once("/**\n") {
            let (body, after_end) = after_start.split_once(" */\n").expect("closed TSDoc");
            blocks.push(format!("/**\n{body} */\n"));
            rest = after_end;
        }
        blocks.join("\n")
    }

    // Assembled from the same version the emitter reads, so a release bump is one edit in
    // Cargo.toml rather than a sweep through every snapshot in this file.
    const HEADER: &str = concat!(
        "// Generated by Oasts ",
        env!("CARGO_PKG_VERSION"),
        ". Do not edit.\n// Config schema version: 1\n// Source digest: digest\n\n"
    );

    #[test]
    fn dropped_cookie_header_never_appears_in_optional_or_required_call_inputs() {
        for required in [false, true] {
            let document = json!({
                "openapi": "3.1.0",
                "info": { "title": "test", "version": "1" },
                "paths": {
                    "/cookie-header": {
                        "get": {
                            "operationId": "cookieHeader",
                            "parameters": [{
                                "name": "Cookie",
                                "in": "header",
                                "required": required,
                                "schema": { "type": "string" }
                            }],
                            "responses": { "204": { "description": "empty" } }
                        }
                    }
                }
            });
            let (content, diagnostics) = emit_operation(document, "cookieheader");

            assert_eq!(
                diagnostics
                    .iter()
                    .filter(|diagnostic| {
                        diagnostic.code == "OASTS5001"
                            && diagnostic.severity == crate::diag::Severity::Warning
                    })
                    .count(),
                1,
                "{diagnostics:#?}"
            );
            assert!(content.contains("export type CookieHeaderInput = {};"));
            assert!(content.contains("params: [],"));
            assert!(content.contains(
                "export async function cookieHeader<S extends string = never>(transport: Transport<S>, input: CookieHeaderInput,"
            ));
            assert!(!content.contains("Cookie:"));
            assert!(!content.contains("name: \"Cookie\""));
        }
    }

    #[test]
    fn content_parameters_emit_typed_and_caller_serialized_inputs() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "paths": {
                "/search": {
                    "get": {
                        "operationId": "search",
                        "parameters": [
                            {
                                "name": "filter",
                                "in": "query",
                                "content": { "application/json": { "schema": {
                                    "type": "object",
                                    "properties": { "tag": { "type": "string" } }
                                } } }
                            },
                            {
                                "name": "doc",
                                "in": "query",
                                "content": { "application/xml": { "schema": { "type": "object" } } }
                            }
                        ],
                        "responses": { "200": { "description": "ok" } }
                    }
                }
            }
        });
        let (content, diagnostics) = emit_operation(document, "search");
        assert!(
            !diagnostics
                .iter()
                .any(|diagnostic| diagnostic.severity == Severity::Error),
            "{diagnostics:#?}"
        );
        assert_eq!(
            diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.code == "OASTS5006")
                .count(),
            1,
        );
        // The JSON content serializer is imported and its descriptor entry flags `content: true`.
        assert!(content.contains("serializeContentJsonQuery"), "{content}");
        assert!(
            content.contains(
                "{ name: \"filter\", location: \"query\", required: false, serialize: serializeContentJsonQuery, allowReserved: false, content: true },"
            ),
            "{content}"
        );
        // The caller-serialized XML parameter forwards through the location default helper unflagged.
        assert!(
            content.contains(
                "{ name: \"doc\", location: \"query\", required: false, serialize: serializeQueryForm, allowReserved: false },"
            ),
            "{content}"
        );
        // Input types: the JSON parameter stays typed; the XML parameter becomes a bare string.
        assert!(content.contains("filter?: {"), "{content}");
        assert!(content.contains("tag?: string;"), "{content}");
        assert!(content.contains("doc?: string;"), "{content}");
    }

    #[test]
    fn delimited_object_parameters_import_object_serializers() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "paths": {
                "/colors": {
                    "get": {
                        "operationId": "getColors",
                        "parameters": [
                            {
                                "name": "space",
                                "in": "query",
                                "style": "spaceDelimited",
                                "explode": false,
                                "schema": {
                                    "type": "object",
                                    "additionalProperties": { "type": "string" }
                                }
                            },
                            {
                                "name": "pipe",
                                "in": "query",
                                "style": "pipeDelimited",
                                "explode": false,
                                "schema": {
                                    "type": "object",
                                    "additionalProperties": { "type": "string" }
                                }
                            }
                        ],
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });

        let (actual, diagnostics) = emit_operation(document, "getcolors");
        assert!(
            actual.contains(
                "import { serializeQueryPipeDelimitedObject, serializeQuerySpaceDelimitedObject } from \"../../runtime/serialize.js\";"
            ),
            "{actual}"
        );
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    }

    #[test]
    fn json_get_operation_module_snapshot() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "paths": {
                "/pets/{petId}": {
                    "get": {
                        "operationId": "getPet",
                        "parameters": [
                            { "name": "petId", "in": "path", "required": true, "description": "The pet identifier.", "schema": { "type": "string" } },
                            { "name": "limit", "in": "query", "description": "The result limit.", "schema": { "type": "integer" } }
                        ],
                        "responses": {
                            "200": {
                                "description": "found",
                                "content": { "application/json": { "schema": { "$ref": "#/components/schemas/Pet" } } }
                            },
                            "default": {
                                "description": "fallback",
                                "content": { "application/json": { "schema": { "type": "string" } } }
                            }
                        }
                    }
                }
            },
            "components": {
                "schemas": {
                    "Pet": {
                        "type": "object",
                        "required": ["id"],
                        "properties": { "id": { "type": "string" } }
                    }
                }
            }
        });
        let expected = format!(
            "{HEADER}import type {{ GetPetResponse200, GetPetResponseDefault }} from \"../../types/operations/getpet.js\";\nimport type {{ RequestPhaseFailure, ResponseMeta, ResponsePhaseFailure, UnknownHttpError }} from \"../../runtime/result.js\";\nimport {{ serializePathSimple, serializeQueryFormExplode }} from \"../../runtime/serialize.js\";\nimport {{ execute, executeOrThrow, type CallOptions, type OperationDescriptor, type Transport }} from \"../../runtime/transport.js\";\n\n// Source: workspace/openapi.json#/paths/~1pets~1{{petId}}/get\n/**\n * @remarks\n * Responses\n * \n * - 200: found\n * - default: fallback\n */\nexport type GetPetInput = {{\n  /**\n   * The pet identifier.\n   */\n  petId: string;\n  /**\n   * The result limit.\n   */\n  limit?: number;\n}};\n\n// Source: workspace/openapi.json#/paths/~1pets~1{{petId}}/get\n/**\n * @remarks\n * Responses\n * \n * - 200: found\n * - default: fallback\n */\nexport type GetPetResult =\n  | {{ outcome: 200; ok: true; status: 200; data: GetPetResponse200; meta: ResponseMeta }}\n  | {{ outcome: \"default\"; ok: true; status: number; data: GetPetResponseDefault; meta: ResponseMeta }}\n  | {{ outcome: \"default\"; ok: false; status: number; error: GetPetResponseDefault; meta: ResponseMeta }}\n  | {{ outcome: \"unmatched\"; ok: false; status: number; error: UnknownHttpError; meta: ResponseMeta }}\n  | ResponsePhaseFailure<200 | \"default\">\n  | RequestPhaseFailure;\n\nexport type GetPetCallArgs<_S extends string> = [options?: CallOptions];\n\n// Source: workspace/openapi.json#/paths/~1pets~1{{petId}}/get\nconst descriptor: OperationDescriptor = {{\n  operationId: \"getPet\",\n  method: \"GET\",\n  path: [\n    [{{ kind: \"literal\", text: \"/\" }}, {{ kind: \"literal\", text: \"pets\" }}],\n    [{{ kind: \"literal\", text: \"/\" }}, {{ kind: \"param\", name: \"petId\" }}],\n  ],\n  params: [\n    {{ name: \"petId\", location: \"path\", required: true, serialize: serializePathSimple, allowReserved: false }},\n    {{ name: \"limit\", location: \"query\", required: false, serialize: serializeQueryFormExplode, allowReserved: false }},\n  ],\n  body: null,\n  accept: \"application/json\",\n  credentialHeaders: [\"authorization\"],\n  security: null,\n  responses: [\n    {{ match: \"200\", kind: \"exact\", status: 200, bodyless: false, media: [[\"application/json\", \"json\"]], hasContentTypeDiscriminant: false }},\n    {{ match: \"default\", kind: \"default\", status: null, bodyless: false, media: [[\"application/json\", \"json\"]], hasContentTypeDiscriminant: false }},\n  ],\n  baseUrl: {{ kind: \"literal\", value: \"https://api.example.test/v1\" }},\n  fetchDefaults: {{}},\n}};\n\n// Source: workspace/openapi.json#/paths/~1pets~1{{petId}}/get\n/**\n * @remarks\n * Successful response data is decoded but unchecked against the OpenAPI schema.\n * \n * Responses\n * \n * - 200: found\n * - default: fallback\n * \n * @returns A typed result covering every documented response and failure.\n */\nexport async function getPet<S extends string = never>(transport: Transport<S>, input: GetPetInput, ...args: GetPetCallArgs<S>): Promise<GetPetResult> {{\n  return execute<GetPetResult>(transport, descriptor, input, args[0]);\n}}\n\n// Source: workspace/openapi.json#/paths/~1pets~1{{petId}}/get\n/**\n * @remarks\n * Successful response data is decoded but unchecked against the OpenAPI schema.\n * \n * Responses\n * \n * - 200: found\n * - default: fallback\n * \n * @returns The successful response data and its response metadata.\n */\nexport async function getPetOrThrow<S extends string = never>(transport: Transport<S>, input: GetPetInput, ...args: GetPetCallArgs<S>): Promise<{{ data: GetPetResponse200; meta: ResponseMeta }} | {{ data: GetPetResponseDefault; meta: ResponseMeta }}> {{\n  return executeOrThrow<GetPetResult>(transport, descriptor, input, args[0]);\n}}\n"
        );
        let expected = expected.replace(
            "export type GetPetInput = {\n  /**\n   * The pet identifier.\n   */\n  petId: string;\n  /**\n   * The result limit.\n   */\n  limit?: number;\n};",
            "export type GetPetInput = {\n  path: {\n    /**\n     * The pet identifier.\n     */\n    petId: string;\n  };\n  query?: {\n    /**\n     * The result limit.\n     */\n    limit?: number;\n  };\n};",
        );
        let (actual, diagnostics) = emit_operation_with_documentation(document, "getpet", true);
        assert_eq!(actual, expected);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    }

    #[test]
    fn multipart_operation_module_snapshot() {
        let document = json!({
            "openapi": "3.0.3",
            "info": { "title": "test", "version": "1" },
            "paths": {
                "/uploads": {
                    "post": {
                        "operationId": "uploadAsset",
                        "requestBody": {
                            "required": true,
                            "content": {
                                "multipart/form-data": {
                                    "schema": {
                                        "type": "object",
                                        "required": ["meta", "title", "file"],
                                        "properties": {
                                            "meta": { "type": "object", "properties": { "tag": { "type": "string" } } },
                                            "title": { "type": "string" },
                                            "file": { "type": "string", "format": "binary" }
                                        }
                                    },
                                    "encoding": {
                                        "meta": { "contentType": "application/json, application/cbor" }
                                    }
                                }
                            }
                        },
                        "responses": { "204": { "description": "stored" } }
                    }
                }
            }
        });
        let expected = format!(
            "{HEADER}import type {{ RequestPhaseFailure, ResponseMeta, ResponsePhaseFailure, UnknownHttpError }} from \"../../runtime/result.js\";\nimport {{ execute, executeOrThrow, multipartBody, type CallOptions, type OperationDescriptor, type Transport }} from \"../../runtime/transport.js\";\n\n// Source: workspace/openapi.json#/paths/~1uploads/post\nexport type UploadAssetInput = {{\n  body: {{\n    meta: {{ body: {{\n      tag?: string;\n    }}; contentType: \"application/json\" | \"application/cbor\" }};\n    title: string;\n    file: Blob | File;\n  }};\n}};\n\n// Source: workspace/openapi.json#/paths/~1uploads/post\nexport type UploadAssetResult =\n  | {{ outcome: 204; ok: true; status: 204; data: undefined; meta: ResponseMeta }}\n  | {{ outcome: \"unmatched\"; ok: false; status: number; error: UnknownHttpError; meta: ResponseMeta }}\n  | ResponsePhaseFailure<204>\n  | RequestPhaseFailure;\n\nexport type UploadAssetCallArgs<_S extends string> = [options?: CallOptions];\n\n// Source: workspace/openapi.json#/paths/~1uploads/post\nconst descriptor: OperationDescriptor = {{\n  operationId: \"uploadAsset\",\n  method: \"POST\",\n  path: [\n    [{{ kind: \"literal\", text: \"/\" }}, {{ kind: \"literal\", text: \"uploads\" }}],\n  ],\n  params: [],\n  body: multipartBody([\n    {{ name: \"meta\", required: true, repeated: false, wrapper: true, payload: \"json\", contentType: {{ kind: \"selected\", admitted: [\"application/json\", \"application/cbor\"] }}, payloads: [\"json\", \"json\"], filename: false }},\n    {{ name: \"title\", required: true, repeated: false, wrapper: false, payload: \"text\", contentType: {{ kind: \"fixed\", value: \"text/plain\" }}, filename: false }},\n    {{ name: \"file\", required: true, repeated: false, wrapper: false, payload: \"binary\", contentType: {{ kind: \"fixed\", value: \"application/octet-stream\" }}, filename: true }},\n  ]),\n  accept: null,\n  credentialHeaders: [\"authorization\"],\n  security: null,\n  responses: [\n    {{ match: \"204\", kind: \"exact\", status: 204, bodyless: false, media: [], hasContentTypeDiscriminant: false }},\n  ],\n  baseUrl: {{ kind: \"literal\", value: \"https://api.example.test/v1\" }},\n  fetchDefaults: {{}},\n}};\n\n// Source: workspace/openapi.json#/paths/~1uploads/post\n/**\n * @remarks\n * Successful response data is decoded but unchecked against the OpenAPI schema.\n * \n * @returns A typed result covering every documented response and failure.\n */\nexport async function uploadAsset<S extends string = never>(transport: Transport<S>, input: UploadAssetInput, ...args: UploadAssetCallArgs<S>): Promise<UploadAssetResult> {{\n  return execute<UploadAssetResult>(transport, descriptor, input, args[0]);\n}}\n\n// Source: workspace/openapi.json#/paths/~1uploads/post\n/**\n * @remarks\n * Successful response data is decoded but unchecked against the OpenAPI schema.\n * \n * @returns The successful response data and its response metadata.\n */\nexport async function uploadAssetOrThrow<S extends string = never>(transport: Transport<S>, input: UploadAssetInput, ...args: UploadAssetCallArgs<S>): Promise<{{ data: undefined; meta: ResponseMeta }}> {{\n  return executeOrThrow<UploadAssetResult>(transport, descriptor, input, args[0]);\n}}\n"
        );
        let (actual, diagnostics) = emit_operation(document, "uploadasset");
        assert_eq!(actual, expected);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    }

    #[test]
    fn repeated_wrapped_multipart_field_takes_an_array_of_wrappers() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "paths": {
                "/uploads": {
                    "post": {
                        "operationId": "uploadFields",
                        "requestBody": {
                            "required": true,
                            "content": {
                                "multipart/form-data": {
                                    "schema": {
                                        "type": "object",
                                        "required": ["metas", "tags", "meta", "files", "cover"],
                                        "properties": {
                                            "metas": {
                                                "type": "array",
                                                "items": { "type": "object", "properties": { "tag": { "type": "string" } } }
                                            },
                                            "tags": { "type": "array", "items": { "type": "string" } },
                                            "meta": { "type": "object", "properties": { "tag": { "type": "string" } } },
                                            "files": {
                                                "type": "array",
                                                "items": { "type": "string", "format": "binary" }
                                            },
                                            "cover": { "type": "string", "format": "binary" }
                                        }
                                    },
                                    "encoding": {
                                        "metas": { "contentType": "application/json, application/cbor" },
                                        "meta": { "contentType": "application/json, application/cbor" }
                                    }
                                }
                            }
                        },
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });
        let (actual, diagnostics) = emit_operation(document, "uploadfields");

        assert!(
            actual.contains(
                "metas: ({ body: {\n      tag?: string;\n    }; contentType: \"application/json\" | \"application/cbor\" })[];"
            ),
            "{actual}"
        );
        assert!(actual.contains("tags: string[];"), "{actual}");
        assert!(
            actual.contains(
                "meta: { body: {\n      tag?: string;\n    }; contentType: \"application/json\" | \"application/cbor\" };"
            ),
            "{actual}"
        );
        assert!(actual.contains("files: (Blob | File)[];"), "{actual}");
        assert!(actual.contains("cover: Blob | File;"), "{actual}");
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    }

    #[test]
    fn repeated_wrapped_multipart_field_imports_its_rendered_item() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "paths": {
                "/upload": {
                    "post": {
                        "operationId": "upload",
                        "requestBody": {
                            "required": true,
                            "content": {
                                "multipart/form-data": {
                                    "schema": {
                                        "type": "object",
                                        "required": ["metas"],
                                        "properties": {
                                            "metas": { "$ref": "#/components/schemas/Metas" }
                                        }
                                    },
                                    "encoding": {
                                        "metas": {
                                            "contentType": "application/json, application/cbor"
                                        }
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
                    "Meta": {
                        "type": "object",
                        "properties": { "tag": { "type": "string" } }
                    },
                    "Metas": {
                        "type": "array",
                        "items": { "$ref": "#/components/schemas/Meta" }
                    }
                }
            }
        });
        let (actual, diagnostics) = emit_operation(document, "upload");

        assert!(
            actual.contains("import type { Meta } from \"../../types/components/meta.js\";"),
            "rendered item import mismatch:\n{actual}"
        );
        assert!(
            !actual.contains("import type { Metas }"),
            "outer array import should be absent:\n{actual}"
        );
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    }

    #[test]
    fn multipart_content_encoding_operation_module_snapshot() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "paths": {
                "/notes": {
                    "post": {
                        "operationId": "uploadNote",
                        "requestBody": {
                            "required": true,
                            "content": {
                                "multipart/form-data": {
                                    "schema": {
                                        "type": "object",
                                        "required": ["note"],
                                        "properties": {
                                            "note": { "type": "string", "contentEncoding": "binary" }
                                        }
                                    }
                                }
                            }
                        },
                        "responses": { "204": { "description": "stored" } }
                    }
                }
            }
        });
        let expected = format!(
            "{HEADER}import type {{ RequestPhaseFailure, ResponseMeta, ResponsePhaseFailure, UnknownHttpError }} from \"../../runtime/result.js\";\nimport {{ execute, executeOrThrow, multipartBody, type CallOptions, type OperationDescriptor, type Transport }} from \"../../runtime/transport.js\";\n\n// Source: workspace/openapi.json#/paths/~1notes/post\nexport type UploadNoteInput = {{\n  body: {{\n    note: string;\n  }};\n}};\n\n// Source: workspace/openapi.json#/paths/~1notes/post\nexport type UploadNoteResult =\n  | {{ outcome: 204; ok: true; status: 204; data: undefined; meta: ResponseMeta }}\n  | {{ outcome: \"unmatched\"; ok: false; status: number; error: UnknownHttpError; meta: ResponseMeta }}\n  | ResponsePhaseFailure<204>\n  | RequestPhaseFailure;\n\nexport type UploadNoteCallArgs<_S extends string> = [options?: CallOptions];\n\n// Source: workspace/openapi.json#/paths/~1notes/post\nconst descriptor: OperationDescriptor = {{\n  operationId: \"uploadNote\",\n  method: \"POST\",\n  path: [\n    [{{ kind: \"literal\", text: \"/\" }}, {{ kind: \"literal\", text: \"notes\" }}],\n  ],\n  params: [],\n  body: multipartBody([\n    {{ name: \"note\", required: true, repeated: false, wrapper: false, payload: \"text\", contentType: {{ kind: \"fixed\", value: \"application/octet-stream\" }}, filename: false }},\n  ]),\n  accept: null,\n  credentialHeaders: [\"authorization\"],\n  security: null,\n  responses: [\n    {{ match: \"204\", kind: \"exact\", status: 204, bodyless: false, media: [], hasContentTypeDiscriminant: false }},\n  ],\n  baseUrl: {{ kind: \"literal\", value: \"https://api.example.test/v1\" }},\n  fetchDefaults: {{}},\n}};\n\n// Source: workspace/openapi.json#/paths/~1notes/post\n/**\n * @remarks\n * Successful response data is decoded but unchecked against the OpenAPI schema.\n * \n * @returns A typed result covering every documented response and failure.\n */\nexport async function uploadNote<S extends string = never>(transport: Transport<S>, input: UploadNoteInput, ...args: UploadNoteCallArgs<S>): Promise<UploadNoteResult> {{\n  return execute<UploadNoteResult>(transport, descriptor, input, args[0]);\n}}\n\n// Source: workspace/openapi.json#/paths/~1notes/post\n/**\n * @remarks\n * Successful response data is decoded but unchecked against the OpenAPI schema.\n * \n * @returns The successful response data and its response metadata.\n */\nexport async function uploadNoteOrThrow<S extends string = never>(transport: Transport<S>, input: UploadNoteInput, ...args: UploadNoteCallArgs<S>): Promise<{{ data: undefined; meta: ResponseMeta }}> {{\n  return executeOrThrow<UploadNoteResult>(transport, descriptor, input, args[0]);\n}}\n"
        );
        let (actual, diagnostics) = emit_operation(document, "uploadnote");
        assert_eq!(actual, expected);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    }

    /// A schemaless 3.1 multipart field with `contentEncoding` (no `type`) carries the already-
    /// encoded string on the wire, so its descriptor mirrors the typed `{ type: string,
    /// contentEncoding }` case: `payload: "text"`, no CTE header, and no `filename` (not a binary
    /// upload). Without the honoring in `default_part_media`, a schemaless field would emit
    /// `payload: "binary"` and a `Blob | File` input instead.
    #[test]
    fn schemaless_content_encoding_multipart_field_emits_text_payload() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "paths": {
                "/notes": {
                    "post": {
                        "operationId": "uploadNote",
                        "requestBody": {
                            "required": true,
                            "content": {
                                "multipart/form-data": {
                                    "schema": {
                                        "type": "object",
                                        "required": ["note"],
                                        "properties": {
                                            "note": { "contentEncoding": "binary" }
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
        let (actual, diagnostics) = emit_operation(document, "uploadnote");

        assert!(actual.contains(
            "{ name: \"note\", required: true, repeated: false, wrapper: false, payload: \"text\", contentType: { kind: \"fixed\", value: \"application/octet-stream\" }, filename: false }"
        ));
        // The schemaless field's input type is its schema shape (`unknown`), not the `Blob | File`
        // a binary upload would demand.
        assert!(actual.contains("note: unknown;"));
        assert!(!actual.contains("Blob | File"));
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    }

    /// A repeated binary upload is an array in the descriptor and in the runtime, which rejects a
    /// lone Blob with `repeated multipart field files must be an array`. The input type used to
    /// promise exactly that lone Blob, so following it produced a call that never left the process.
    #[test]
    fn a_repeated_binary_upload_takes_an_array() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "paths": {
                "/uploads": {
                    "post": {
                        "operationId": "uploadFiles",
                        "requestBody": {
                            "required": true,
                            "content": {
                                "multipart/form-data": {
                                    "schema": {
                                        "type": "object",
                                        "required": ["files", "cover"],
                                        "properties": {
                                            "files": {
                                                "type": "array",
                                                "items": { "type": "string", "format": "binary" }
                                            },
                                            "cover": { "type": "string", "format": "binary" }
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
        let (actual, diagnostics) = emit_operation(document, "uploadfiles");

        assert!(actual.contains("files: (Blob | File)[];"), "{actual}");
        assert!(
            actual.contains("\"files\", required: true, repeated: true"),
            "{actual}"
        );
        // The singular field is the control: it keeps the bare union and its `repeated: false`.
        assert!(actual.contains("cover: Blob | File;"), "{actual}");
        assert!(
            actual.contains("\"cover\", required: true, repeated: false"),
            "{actual}"
        );
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    }

    /// Only an optional body is wrapped: the descriptor of a required body keeps its bare encoder,
    /// and the import of `optionalBody` appears with the wrapper alone. A content-discriminated body
    /// is wrapped once, outside its arms.
    #[test]
    fn an_optional_request_body_is_wrapped_and_a_required_one_is_not() {
        let json_schema = json!({ "type": "object", "properties": { "a": { "type": "string" } } });
        let cases = [
            (
                json!({ "application/json": { "schema": json_schema } }),
                "jsonBody(\"application/json\")",
            ),
            (
                json!({ "text/plain": { "schema": { "type": "string" } } }),
                "textBody(\"text/plain\")",
            ),
            (
                json!({ "application/octet-stream": { "schema": { "type": "string", "format": "binary" } } }),
                "binaryBody(\"application/octet-stream\")",
            ),
            (
                json!({ "application/x-www-form-urlencoded": { "schema": json_schema } }),
                "urlencodedBody(\"application/x-www-form-urlencoded\", [\n    { name: \"a\", required: false, payloads: [\"text\"] },\n  ])",
            ),
            (
                json!({ "multipart/form-data": { "schema": json_schema } }),
                "multipartBody([\n    { name: \"a\", required: false, repeated: false, wrapper: false, payload: \"text\", contentType: { kind: \"fixed\", value: \"text/plain\" }, filename: false },\n  ])",
            ),
            (
                json!({
                    "application/json": { "schema": json_schema },
                    "text/plain": { "schema": { "type": "string" } }
                }),
                "discriminatedBody([\n    [\"application/json\", jsonBody(\"application/json\")],\n    [\"text/plain\", textBody(\"text/plain\")],\n  ])",
            ),
        ];
        for (content, encoder) in cases {
            for required in [true, false] {
                let document = json!({
                    "openapi": "3.1.0",
                    "info": { "title": "test", "version": "1" },
                    "paths": {
                        "/things": {
                            "post": {
                                "operationId": "sendThing",
                                "requestBody": { "required": required, "content": content },
                                "responses": { "204": { "description": "ok" } }
                            }
                        }
                    }
                });
                let (actual, diagnostics) = emit_operation(document, "sendthing");
                let expected = if required {
                    format!("  body: {encoder},\n")
                } else {
                    format!("  body: optionalBody({encoder}),\n")
                };
                assert!(
                    actual.contains(&expected),
                    "{encoder} required={required}\n{actual}"
                );
                assert_eq!(
                    actual.contains("optionalBody"),
                    !required,
                    "{encoder} required={required}\n{actual}"
                );
                assert_eq!(
                    actual.contains(", optionalBody, "),
                    !required,
                    "{encoder} required={required}\n{actual}"
                );
                assert!(diagnostics.is_empty(), "{diagnostics:#?}");
            }
        }
    }

    #[test]
    fn content_discriminated_request_body_module_snapshot() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "paths": {
                "/messages": {
                    "post": {
                        "operationId": "sendMessage",
                        "requestBody": {
                            "required": true,
                            "content": {
                                "application/json": { "schema": { "type": "object", "required": ["text"], "properties": { "text": { "type": "string" } } } },
                                "text/plain": { "schema": { "type": "string" } }
                            }
                        },
                        "responses": {
                            "200": { "description": "sent", "content": { "text/plain": { "schema": { "type": "string" } } } }
                        }
                    }
                }
            }
        });
        let expected = format!(
            "{HEADER}import type {{ SendMessageRequest, SendMessageResponse200 }} from \"../../types/operations/sendmessage.js\";\nimport type {{ RequestPhaseFailure, ResponseMeta, ResponsePhaseFailure, UnknownHttpError }} from \"../../runtime/result.js\";\nimport {{ discriminatedBody, execute, executeOrThrow, jsonBody, textBody, type CallOptions, type OperationDescriptor, type Transport }} from \"../../runtime/transport.js\";\n\n// Source: workspace/openapi.json#/paths/~1messages/post\nexport type SendMessageInput = {{\n  body: {{ contentType: \"application/json\"; body: SendMessageRequest[\"body\"] }} | {{ contentType: \"text/plain\"; body: string }};\n}};\n\n// Source: workspace/openapi.json#/paths/~1messages/post\nexport type SendMessageResult =\n  | {{ outcome: 200; ok: true; status: 200; data: SendMessageResponse200; meta: ResponseMeta }}\n  | {{ outcome: \"unmatched\"; ok: false; status: number; error: UnknownHttpError; meta: ResponseMeta }}\n  | ResponsePhaseFailure<200>\n  | RequestPhaseFailure;\n\nexport type SendMessageCallArgs<_S extends string> = [options?: CallOptions];\n\n// Source: workspace/openapi.json#/paths/~1messages/post\nconst descriptor: OperationDescriptor = {{\n  operationId: \"sendMessage\",\n  method: \"POST\",\n  path: [\n    [{{ kind: \"literal\", text: \"/\" }}, {{ kind: \"literal\", text: \"messages\" }}],\n  ],\n  params: [],\n  body: discriminatedBody([\n    [\"application/json\", jsonBody(\"application/json\")],\n    [\"text/plain\", textBody(\"text/plain\")],\n  ]),\n  accept: \"text/plain\",\n  credentialHeaders: [\"authorization\"],\n  security: null,\n  responses: [\n    {{ match: \"200\", kind: \"exact\", status: 200, bodyless: false, media: [[\"text/plain\", \"text\"]], hasContentTypeDiscriminant: false }},\n  ],\n  baseUrl: {{ kind: \"literal\", value: \"https://api.example.test/v1\" }},\n  fetchDefaults: {{}},\n}};\n\n// Source: workspace/openapi.json#/paths/~1messages/post\n/**\n * @remarks\n * Successful response data is decoded but unchecked against the OpenAPI schema.\n * \n * @returns A typed result covering every documented response and failure.\n */\nexport async function sendMessage<S extends string = never>(transport: Transport<S>, input: SendMessageInput, ...args: SendMessageCallArgs<S>): Promise<SendMessageResult> {{\n  return execute<SendMessageResult>(transport, descriptor, input, args[0]);\n}}\n\n// Source: workspace/openapi.json#/paths/~1messages/post\n/**\n * @remarks\n * Successful response data is decoded but unchecked against the OpenAPI schema.\n * \n * @returns The successful response data and its response metadata.\n */\nexport async function sendMessageOrThrow<S extends string = never>(transport: Transport<S>, input: SendMessageInput, ...args: SendMessageCallArgs<S>): Promise<{{ data: SendMessageResponse200; meta: ResponseMeta }}> {{\n  return executeOrThrow<SendMessageResult>(transport, descriptor, input, args[0]);\n}}\n"
        );
        let (actual, diagnostics) = emit_operation(document, "sendmessage");
        assert_eq!(actual, expected);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    }

    #[test]
    fn body_named_parameter_and_request_body_render_in_distinct_groups() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "paths": {
                "/collision": {
                    "post": {
                        "operationId": "collideBody",
                        "parameters": [
                            { "name": "body", "in": "query", "schema": { "type": "string" } }
                        ],
                        "requestBody": {
                            "content": {
                                "application/json": { "schema": { "type": "string" } }
                            }
                        },
                        "responses": { "204": { "description": "done" } }
                    }
                }
            }
        });
        let (actual, diagnostics) = emit_operation(document, "collidebody");

        assert!(actual.contains(
            "export type CollideBodyInput = {\n  query?: {\n    body?: string;\n  };\n  body?: CollideBodyRequest[\"body\"];\n};"
        ));
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    }

    #[test]
    fn cookie_parameter_emits_form_serializer_and_cookie_group() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "paths": {
                "/session": {
                    "get": {
                        "operationId": "readSession",
                        "parameters": [
                            { "name": "sid", "in": "cookie", "schema": { "type": "string" } }
                        ],
                        "responses": { "204": { "description": "done" } }
                    }
                }
            }
        });
        let (actual, diagnostics) = emit_operation(document, "readsession");

        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert!(
            actual.contains("import { serializeQueryForm } from \"../../runtime/serialize.js\";"),
            "cookie serializer import missing:\n{actual}"
        );
        assert!(
            actual.contains("  cookie?: {\n    sid?: string;\n  };"),
            "cookie input group missing:\n{actual}"
        );
        assert!(
            actual.contains(
                "{ name: \"sid\", location: \"cookie\", required: false, serialize: serializeQueryForm, allowReserved: false }"
            ),
            "cookie descriptor param missing:\n{actual}"
        );
    }

    #[test]
    fn same_wire_name_parameters_render_in_distinct_location_groups() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "paths": {
                "/items/{id}": {
                    "get": {
                        "operationId": "collideParameters",
                        "parameters": [
                            { "name": "id", "in": "path", "required": true, "schema": { "type": "string" } },
                            { "name": "id", "in": "query", "schema": { "type": "string" } }
                        ],
                        "responses": { "204": { "description": "done" } }
                    }
                }
            }
        });
        let (actual, diagnostics) = emit_operation(document, "collideparameters");

        assert!(actual.contains(
            "export type CollideParametersInput = {\n  path: {\n    id: string;\n  };\n  query?: {\n    id?: string;\n  };\n};"
        ));
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    }

    #[test]
    fn input_groups_render_in_fixed_location_order() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "paths": {
                "/items/{item-id}": {
                    "get": {
                        "operationId": "getItem",
                        "parameters": [
                            { "name": "X-Trace", "in": "header", "required": true, "schema": { "type": "string" } },
                            { "name": "limit", "in": "query", "schema": { "type": "integer" } },
                            { "name": "item-id", "in": "path", "required": true, "schema": { "type": "string" } }
                        ],
                        "responses": { "204": { "description": "done" } }
                    }
                }
            }
        });
        let (actual, diagnostics) = emit_operation(document, "getitem");

        assert!(actual.contains(
            "export type GetItemInput = {\n  path: {\n    \"item-id\": string;\n  };\n  query?: {\n    limit?: number;\n  };\n  header: {\n    \"X-Trace\": string;\n  };\n};"
        ));
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    }

    /// A multipart field with an explicit `style` on an object-shaped schema has no OAS-defined
    /// per-part serialization: OASTS5112 (`crates/oasts-core/src/client_model.rs`) rejects it
    /// instead of the retired pinned behavior this test replaces, where `field_payload` silently
    /// classified it the same as a JSON content field with no content-type header — a wire format
    /// the spec never sanctions.
    ///
    /// The client-model plan is still produced (`FieldSerializationPlan::Style` on the object
    /// schema, unchanged) so downstream planning has something to consult, but real generation
    /// never reaches emission for it: `pipeline::compile` returns `None` as soon as
    /// `sink.has_errors()`, before `emit_client_from_model` runs. This test stops at
    /// `build_client_model` accordingly, rather than asserting on TS text that
    /// `write_multipart_field` — deliberately unchanged — would still render verbatim.
    #[test]
    fn styled_object_multipart_field_is_rejected() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "paths": {
                "/styled-object": {
                    "post": {
                        "operationId": "styledObjectField",
                        "requestBody": {
                            "required": true,
                            "content": {
                                "multipart/form-data": {
                                    "schema": {
                                        "type": "object",
                                        "required": ["meta"],
                                        "properties": {
                                            "meta": {
                                                "type": "object",
                                                "properties": { "tag": { "type": "string" } }
                                            }
                                        }
                                    },
                                    "encoding": {
                                        "meta": { "style": "form" }
                                    }
                                }
                            }
                        },
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });
        let (_temp, analyzed, config, _source_tuples) = analyzed(&document);
        let mut sink = DiagnosticSink::new();
        let client = build_client_model(&analyzed, &config, &mut sink);

        let diagnostic = sink
            .as_slice()
            .iter()
            .find(|diagnostic| diagnostic.code == "OASTS5112")
            .expect("OASTS5112 diagnostic");
        assert_eq!(diagnostic.severity, Severity::Error);
        assert_eq!(
            diagnostic.json_pointer.as_deref(),
            Some(
                "/paths/~1styled-object/post/requestBody/content/multipart~1form-data/encoding/meta"
            )
        );
        assert_eq!(
            diagnostic.message,
            "multipart field 'meta' has no defined per-part serialization for Form/explode=true with this schema shape; use encoding.contentType instead"
        );

        let fields = client.operations[0]
            .body_plan
            .as_ref()
            .expect("body plan")
            .multipart_fields()
            .expect("multipart fields");
        assert!(matches!(
            &fields[0].serialization,
            FieldSerializationPlan::Style {
                style: ParamStyle::Form,
                ..
            }
        ));
    }

    /// A styled primitive field has a defined per-part serialization for any style/explode
    /// combination (OASTS5112's SUPPORTED case): it keeps the exact `text` payload emission this
    /// pins, unchanged from before the admission matrix landed.
    #[test]
    fn styled_primitive_multipart_field_emits_text_payload() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "paths": {
                "/styled-primitive": {
                    "post": {
                        "operationId": "styledPrimitiveField",
                        "requestBody": {
                            "required": true,
                            "content": {
                                "multipart/form-data": {
                                    "schema": {
                                        "type": "object",
                                        "required": ["note"],
                                        "properties": {
                                            "note": { "type": "string" }
                                        }
                                    },
                                    "encoding": {
                                        "note": { "style": "form", "explode": false }
                                    }
                                }
                            }
                        },
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });
        let (actual, diagnostics) = emit_operation(document, "styledprimitivefield");

        assert!(actual.contains(
            "{ name: \"note\", required: true, repeated: false, wrapper: false, payload: \"text\", contentType: { kind: \"none\" }, filename: false }"
        ));
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    }

    /// An exploded `form`-style array of primitives has a defined per-part serialization (OASTS5112's
    /// SUPPORTED array case): it keeps the `repeated` descriptor, unchanged from before the
    /// admission matrix landed.
    #[test]
    fn styled_primitive_array_multipart_field_repeats_parts() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "paths": {
                "/styled-tags": {
                    "post": {
                        "operationId": "styledTagsArray",
                        "requestBody": {
                            "required": true,
                            "content": {
                                "multipart/form-data": {
                                    "schema": {
                                        "type": "object",
                                        "required": ["tags"],
                                        "properties": {
                                            "tags": { "type": "array", "items": { "type": "string" } }
                                        }
                                    },
                                    "encoding": {
                                        "tags": { "style": "form", "explode": true }
                                    }
                                }
                            }
                        },
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });
        let (actual, diagnostics) = emit_operation(document, "styledtagsarray");

        assert!(actual.contains(
            "{ name: \"tags\", required: true, repeated: true, wrapper: false, payload: \"text\", contentType: { kind: \"none\" }, filename: false }"
        ));
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    }

    #[test]
    fn distinct_parameter_properties_render() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "paths": {
                "/items/{id}": {
                    "get": {
                        "operationId": "distinctParameters",
                        "parameters": [
                            { "name": "id", "in": "path", "required": true, "schema": { "type": "string" } },
                            { "name": "filter", "in": "query", "schema": { "type": "string" } }
                        ],
                        "responses": { "204": { "description": "done" } }
                    }
                }
            }
        });
        let (actual, diagnostics) = emit_operation(document, "distinctparameters");

        assert!(actual.contains("id: string;"));
        assert!(actual.contains("filter?: string;"));
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    }

    #[test]
    fn client_tsdoc_mapping_snapshot() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "paths": {
                "/pets/{petId}": {
                    "get": {
                        "operationId": "readPet",
                        "summary": "Read a pet.",
                        "description": "Loads one pet.",
                        "deprecated": true,
                        "externalDocs": {
                            "url": "https://docs.example.test/pets",
                            "description": "Pet guide"
                        },
                        "parameters": [
                            {
                                "name": "petId",
                                "in": "path",
                                "required": true,
                                "description": "The pet identifier.",
                                "schema": { "type": "string" }
                            },
                            {
                                "name": "limit",
                                "in": "query",
                                "description": "The result limit.",
                                "schema": { "type": "integer" }
                            }
                        ],
                        "responses": {
                            "200": { "description": "Found." },
                            "404": { "description": "Missing." }
                        }
                    }
                }
            }
        });
        let (module, diagnostics) = emit_operation_with_documentation(document, "readpet", true);
        let declaration = "/**\n * Read a pet.\n * \n * @remarks\n * Loads one pet.\n * \n * Responses\n * \n * - 200: Found.\n * - 404: Missing.\n * \n * @deprecated This operation is deprecated.\n * \n * @see {@link https://docs.example.test/pets | Pet guide}\n */\n";
        let pet_id_property = "/**\n     * The pet identifier.\n     */\n";
        let limit_property = "/**\n     * The result limit.\n     */\n";
        let result_function = "/**\n * Read a pet.\n * \n * @remarks\n * Successful response data is decoded but unchecked against the OpenAPI schema.\n * \n * Loads one pet.\n * \n * Responses\n * \n * - 200: Found.\n * - 404: Missing.\n * \n * @deprecated This operation is deprecated.\n * \n * @returns A typed result covering every documented response and failure.\n * \n * @see {@link https://docs.example.test/pets | Pet guide}\n */\n";
        let throw_function = result_function.replace(
            "@returns A typed result covering every documented response and failure.",
            "@returns The successful response data and its response metadata.",
        );
        assert_eq!(
            tsdoc_blocks(&module),
            [
                declaration,
                pet_id_property,
                limit_property,
                declaration,
                result_function,
                &throw_function,
            ]
            .join("\n")
        );
        assert_eq!(module.matches("@returns").count(), 2);
        assert!(!module.contains("@param"));
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    }

    #[test]
    fn input_parameter_docs_use_safe_property_tsdoc_and_skip_undocumented_properties() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "paths": {
                "/trace": {
                    "get": {
                        "operationId": "traceCall",
                        "parameters": [
                            {
                                "name": "X-Trace",
                                "in": "header",
                                "description": "Line one.\n@deprecated fake\n*/",
                                "schema": { "type": "string" }
                            },
                            {
                                "name": "undocumented",
                                "in": "query",
                                "schema": { "type": "boolean" }
                            }
                        ],
                        "responses": { "204": { "description": "done" } }
                    }
                }
            }
        });
        let (_temp, analyzed, mut config, _source_tuples) =
            analyzed_with_options(&document, false, true);
        config.documentation.summary = false;
        let mut sink = DiagnosticSink::new();
        let client = build_client_model(&analyzed, &config, &mut sink);
        let mut registrar = Registrar::new(&mut sink);
        let model = EmissionModel::new(&analyzed, &config, "digest".to_owned(), &mut registrar);
        let files = emit_client_from_model(&model, &mut registrar, &client);
        drop(model);
        let operation = files
            .iter()
            .find(|file| file.relative_path == "client/operations/tracecall.ts")
            .expect("operation");

        assert!(operation.content.contains(
            "  query?: {\n    undocumented?: boolean;\n  };\n  header?: {\n    /**\n     * @remarks\n     * Line one.\n     * \\@deprecated fake\n     * *\\/\n     */\n    \"X-Trace\"?: string;\n  };"
        ));
        assert!(!operation.content.contains("@param"));
        assert!(sink.as_slice().is_empty(), "{:#?}", sink.as_slice());

        let mut disabled_property_docs = String::new();
        let mut disabled_documentation = config.documentation.clone();
        disabled_documentation.enabled = false;
        write_parameter_property_tsdoc(
            &mut disabled_property_docs,
            "Hidden.",
            &disabled_documentation,
            2,
        );
        assert!(disabled_property_docs.is_empty());

        // The shared renderer also serves real flat-signature parameters; cover that
        // branch independently from this request-object caller.
        let mut flat_parameter_docs = String::new();
        write_client_operation_tsdoc(
            &mut flat_parameter_docs,
            &analyzed.ir.operations[0],
            &config.documentation,
            ClientDocKind::ResultFunction,
            false,
            StreamedUnits::None,
            &[],
        );
        assert!(flat_parameter_docs.contains("@param X-Trace - Line one."));
    }

    #[test]
    fn aggregate_client_module_snapshot_and_disabled_absence() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "paths": {
                "/first": {
                    "get": {
                        "operationId": "firstCall",
                        "responses": { "204": { "description": "done" } }
                    }
                },
                "/second": {
                    "post": {
                        "operationId": "secondCall",
                        "responses": { "204": { "description": "done" } }
                    }
                }
            }
        });
        let (_temp, aggregate_analyzed, config, _source_tuples) =
            analyzed_with_aggregate(&document, true);
        let mut sink = DiagnosticSink::new();
        let client = build_client_model(&aggregate_analyzed, &config, &mut sink);
        let mut registrar = Registrar::new(&mut sink);
        let model = EmissionModel::new(
            &aggregate_analyzed,
            &config,
            "digest".to_owned(),
            &mut registrar,
        );
        let files = emit_client_from_model(&model, &mut registrar, &client);
        drop(model);
        let aggregate = files
            .iter()
            .find(|file| file.relative_path == "client/api.ts")
            .expect("aggregate module");
        let expected = format!(
            "{HEADER}import {{ firstCall, firstCallOrThrow }} from \"./operations/firstcall.js\";\nimport {{ secondCall, secondCallOrThrow }} from \"./operations/secondcall.js\";\n\nexport const api = {{ firstCall, firstCallOrThrow, secondCall, secondCallOrThrow }} as const;\n"
        );
        assert_eq!(aggregate.content, expected);
        assert!(sink.as_slice().is_empty(), "{:#?}", sink.as_slice());

        let (_temp, analyzed, config, _source_tuples) = analyzed(&document);
        let mut sink = DiagnosticSink::new();
        let client = build_client_model(&analyzed, &config, &mut sink);
        let mut registrar = Registrar::new(&mut sink);
        let model = EmissionModel::new(&analyzed, &config, "digest".to_owned(), &mut registrar);
        let files = emit_client_from_model(&model, &mut registrar, &client);
        assert!(
            files
                .iter()
                .all(|file| file.relative_path != "client/api.ts")
        );
    }

    /// Every client file and diagnostic for `document` under an aggregate client whose unchecked-data policy warns, so the client-only warnings an operation can raise are all visible.
    fn emit_warning_client(document: &Value) -> (Vec<GeneratedFile>, Vec<Diagnostic>) {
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
            "artifacts": { "types": true, "client": true },
            "client": {
                "authEnforcement": "types",
                "aggregate": true,
                "baseUrl": { "source": "literal", "value": "https://api.example.test/v1" }
            },
            "validation": { "engine": "off", "unchecked": "warn" }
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
        let client = build_client_model(&analyzed, &config, &mut sink);
        let mut registrar = Registrar::new(&mut sink);
        let model = EmissionModel::new(&analyzed, &config, "digest".to_owned(), &mut registrar);
        let files = emit_client_from_model(&model, &mut registrar, &client);
        drop(model);
        (files, sink.into_sorted_vec())
    }

    #[test]
    fn a_method_fetch_forbids_gets_no_client_function_and_one_warning() {
        // Each forbidden operation carries what would otherwise raise a client warning or pull in a helper region; `LOCK` carries the same and is sent.
        let operation = |operation_id: &str, sse: bool| {
            let stream = if sse {
                json!({ "text/event-stream": { "itemSchema": { "type": "object", "properties": { "data": { "type": "string" } } } } })
            } else {
                json!({ "application/octet-stream": { "x-oasts-streaming": true } })
            };
            json!({
                "operationId": operation_id,
                "parameters": [{
                    "name": "filter",
                    "in": "query",
                    "content": { "application/x-custom": { "schema": { "type": "string" } } }
                }],
                "responses": { "200": { "description": "ok", "content": stream } }
            })
        };
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "Forbidden", "version": "1.0.0" },
            "paths": {
                "/locks": {
                    "trace": operation("traceLocks", true),
                    "additionalOperations": {
                        "CONNECT": operation("connectLocks", true),
                        "Track": operation("trackLocks", false),
                        "LOCK": operation("lockLocks", false)
                    }
                }
            }
        });
        let (files, diagnostics) = emit_warning_client(&document);
        assert_eq!(
            diagnostics
                .iter()
                .map(|diagnostic| (
                    diagnostic.code,
                    diagnostic.severity,
                    diagnostic.json_pointer.as_deref().unwrap_or_default(),
                    diagnostic.message.as_str()
                ))
                .collect::<Vec<_>>(),
            [
                (
                    "OASTS5006",
                    Severity::Warning,
                    "/paths/~1locks/additionalOperations/LOCK/parameters/0",
                    "parameter 'filter' media type 'application/x-custom' is caller-serialized; input is the pre-serialized string"
                ),
                (
                    "OASTS5206",
                    Severity::Warning,
                    "/paths/~1locks/additionalOperations/LOCK/responses/200/content/application~1octet-stream",
                    "response key '200' streams 'application/octet-stream' as raw bytes, which carries no schema and is never validated"
                ),
                (
                    "OASTS5501",
                    Severity::Warning,
                    "/paths/~1locks/additionalOperations/CONNECT",
                    "HTTP method 'CONNECT' gets no client function: Fetch forbids sending it, so every call would fail before a request is made"
                ),
                (
                    "OASTS5501",
                    Severity::Warning,
                    "/paths/~1locks/trace",
                    "HTTP method 'TRACE' gets no client function: Fetch forbids sending it, so every call would fail before a request is made"
                ),
                (
                    "OASTS5501",
                    Severity::Warning,
                    "/paths/~1locks/additionalOperations/Track",
                    "HTTP method 'Track' gets no client function: Fetch forbids sending it, so every call would fail before a request is made"
                ),
            ]
        );
        let mut paths = files
            .iter()
            .map(|file| file.relative_path.as_str())
            .collect::<Vec<_>>();
        paths.sort_unstable();
        assert_eq!(
            paths,
            [
                "client/api.ts",
                "client/operations/locklocks.ts",
                "runtime/result.ts",
                "runtime/serialize.ts",
                "runtime/standard-schema.ts",
                "runtime/transport.ts",
            ]
        );
        let aggregate = files
            .iter()
            .find(|file| file.relative_path == "client/api.ts")
            .expect("aggregate module");
        assert_eq!(
            aggregate.content,
            format!(
                "{HEADER}import {{ lockLocks, lockLocksOrThrow }} from \"./operations/locklocks.js\";\n\nexport const api = {{ lockLocks, lockLocksOrThrow }} as const;\n"
            )
        );
        // Only an omitted operation declares a response stream of events, so the runtime carries no event decoder.
        assert!(!runtime_file(&files, "serialize.ts").contains("decodeSseStream"));
    }

    #[test]
    fn a_document_whose_only_operation_is_a_trace_gets_a_client_with_no_function() {
        // The XML object response would be refused with OASTS5201 on an operation the client plans.
        for version in ["3.0.3", "3.1.1", "3.2.0"] {
            let document = json!({
                "openapi": version,
                "info": { "title": "Trace only", "version": "1.0.0" },
                "paths": {
                    "/locks": {
                        "trace": {
                            "operationId": "traceLocks",
                            "responses": {
                                "200": {
                                    "description": "traced",
                                    "content": {
                                        "application/xml": {
                                            "schema": { "type": "object", "properties": { "id": { "type": "string" } } }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            });
            let (files, diagnostics) = emit_warning_client(&document);
            assert_eq!(
                diagnostics
                    .iter()
                    .map(|diagnostic| (
                        diagnostic.code,
                        diagnostic.json_pointer.as_deref().unwrap_or_default(),
                        diagnostic.message.as_str()
                    ))
                    .collect::<Vec<_>>(),
                [(
                    "OASTS5501",
                    "/paths/~1locks/trace",
                    "HTTP method 'TRACE' gets no client function: Fetch forbids sending it, so every call would fail before a request is made"
                )],
                "{version}"
            );
            let mut paths = files
                .iter()
                .map(|file| file.relative_path.as_str())
                .collect::<Vec<_>>();
            paths.sort_unstable();
            assert_eq!(
                paths,
                [
                    "client/api.ts",
                    "runtime/result.ts",
                    "runtime/serialize.ts",
                    "runtime/standard-schema.ts",
                    "runtime/transport.ts",
                ],
                "{version}"
            );
            let aggregate = files
                .iter()
                .find(|file| file.relative_path == "client/api.ts")
                .expect("aggregate module");
            assert_eq!(
                aggregate.content,
                format!("{HEADER}export const api = {{  }} as const;\n"),
                "{version}"
            );
        }
    }

    // --- multipart response decoding ------------------------------------------------------------

    /// Emits every client file for `document`, so a test can read both an operation module and the
    /// helper-subset `serialize.ts` that operation's descriptor pulled in.
    fn emit_all_client_files(document: &Value) -> (Vec<GeneratedFile>, Vec<Diagnostic>) {
        let (_temp, analyzed, config, _source_tuples) = analyzed(document);
        let mut sink = DiagnosticSink::new();
        let client = build_client_model(&analyzed, &config, &mut sink);
        let mut registrar = Registrar::new(&mut sink);
        let model = EmissionModel::new(&analyzed, &config, "digest".to_owned(), &mut registrar);
        let files = emit_client_from_model(&model, &mut registrar, &client);
        drop(model);
        (files, sink.into_sorted_vec())
    }

    fn runtime_file(files: &[GeneratedFile], name: &str) -> String {
        files
            .iter()
            .find(|file| file.relative_path == format!("runtime/{name}"))
            .expect("runtime file")
            .content
            .clone()
    }

    fn multipart_response_document(schema: Value) -> Value {
        json!({
            "openapi": "3.0.3",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/bundle": {
                    "get": {
                        "operationId": "getbundle",
                        "responses": {
                            "200": { "description": "ok", "content": { "multipart/form-data": { "schema": schema } } }
                        }
                    }
                }
            }
        })
    }

    #[test]
    fn multipart_response_emits_a_part_plan_and_the_decoded_object_type() {
        let document = multipart_response_document(json!({
            "type": "object",
            "required": ["manifest", "archive"],
            "additionalProperties": false,
            "properties": {
                "manifest": { "type": "object", "properties": { "name": { "type": "string" } } },
                "readme": { "type": "string" },
                "archive": { "type": "string", "format": "binary" },
                "thumbnails": { "type": "array", "items": { "type": "string", "format": "binary" } },
                "labels": { "type": "array", "items": { "type": "string" } },
                "encoded": { "type": "string", "format": "byte" },
                "extra": {}
            }
        }));
        let (files, diagnostics) = emit_all_client_files(&document);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let actual = operation_file(&files, "getbundle");

        // Each declared property carries its own classification, and only binary overrides the
        // schema's own type.
        assert!(
            actual.contains(
                "data: {\n    manifest: {\n      name?: string;\n    };\n    readme?: string;\n    archive: Uint8Array;\n    thumbnails?: Uint8Array[];\n    labels?: string[];\n    encoded?: string;\n    extra?: unknown;\n  }; meta: ResponseMeta"
            ),
            "{actual}"
        );
        // `additionalProperties: false` leaves the object closed, so no index signature.
        assert!(!actual.contains("[key: string]"), "{actual}");
        assert!(actual.contains(
            "media: [[\"multipart/form-data\", { decode: decodeMultipartResponse, plan: { parts: [{ name: \"manifest\", payload: \"json\", repeated: false }, { name: \"readme\", payload: \"text\", repeated: false }, { name: \"archive\", payload: \"binary\", repeated: false }, { name: \"thumbnails\", payload: \"binary\", repeated: true }, { name: \"labels\", payload: \"text\", repeated: true }, { name: \"encoded\", payload: \"text\", repeated: false }, { name: \"extra\", payload: \"wire\", repeated: false }], additional: { payload: \"wire\", repeated: false } } }]]"
        ), "{actual}");
        assert!(
            actual.contains(
                "import { decodeMultipartResponse } from \"../../runtime/serialize.js\";"
            ),
            "{actual}"
        );
        // The status-wide alias renders as `unknown` in the types artifact, so the operation module
        // must not import it.
        assert!(!actual.contains("GetbundleResponse200"), "{actual}");
        assert!(
            runtime_file(&files, "serialize.ts")
                .contains("export function decodeMultipartResponse"),
        );
    }

    #[test]
    fn multipart_response_widens_the_index_signature_over_declared_properties() {
        let document = multipart_response_document(json!({
            "type": "object",
            "additionalProperties": { "type": "string" },
            "properties": { "archive": { "type": "string", "format": "binary" } }
        }));
        let (files, diagnostics) = emit_all_client_files(&document);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let actual = operation_file(&files, "getbundle");

        // A declared property must be assignable to the index type, and `Uint8Array` is not a
        // `string`, so the index signature unions both.
        assert!(
            actual.contains("archive?: Uint8Array;\n    [key: string]: string | Uint8Array;\n  }"),
            "{actual}"
        );
        assert!(
            actual.contains("additional: { payload: \"text\", repeated: false } } }"),
            "{actual}"
        );
    }

    #[test]
    fn multipart_response_index_signature_names_each_member_type_once() {
        // `title` renders as the fallback's own `string` and `cover` repeats `archive`'s
        // `Uint8Array`, so neither may add a second copy of a type the union already has.
        let document = multipart_response_document(json!({
            "type": "object",
            "additionalProperties": { "type": "string" },
            "properties": {
                "title": { "type": "string" },
                "archive": { "type": "string", "format": "binary" },
                "cover": { "type": "string", "format": "binary" }
            }
        }));
        let (files, diagnostics) = emit_all_client_files(&document);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let actual = operation_file(&files, "getbundle");

        assert!(
            actual.contains(
                "data: {\n    title?: string;\n    archive?: Uint8Array;\n    cover?: Uint8Array;\n    [key: string]: string | Uint8Array;\n  }; meta: ResponseMeta"
            ),
            "{actual}"
        );
    }

    #[test]
    fn or_throw_collapses_success_arms_with_the_same_envelope() {
        // 201 and 204 both carry no body, so both success arms resolve to the same envelope and
        // `orThrow` names it once.
        let document = json!({
            "openapi": "3.0.3",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/jobs": {
                    "post": {
                        "operationId": "startjob",
                        "responses": {
                            "201": { "description": "created" },
                            "204": { "description": "already running" }
                        }
                    }
                }
            }
        });
        let (files, diagnostics) = emit_all_client_files(&document);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let actual = operation_file(&files, "startjob");

        assert!(
            actual.contains(
                "...args: StartjobCallArgs<S>): Promise<{ data: undefined; meta: ResponseMeta }> {\n"
            ),
            "{actual}"
        );
    }

    #[test]
    fn multipart_response_without_an_object_schema_is_a_bare_index_signature() {
        let (files, diagnostics) = emit_all_client_files(&multipart_response_document(json!({})));
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let actual = operation_file(&files, "getbundle");

        assert!(
            actual.contains("data: {\n    [key: string]: unknown;\n  }"),
            "{actual}"
        );
        assert!(
            actual.contains(
                "plan: { parts: [], additional: { payload: \"wire\", repeated: false } }"
            ),
            "{actual}"
        );

        // A closed object with no declared property admits nothing at all.
        let (empty, diagnostics) = emit_all_client_files(&multipart_response_document(
            json!({ "type": "object", "additionalProperties": false }),
        ));
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let empty = operation_file(&empty, "getbundle");
        assert!(empty.contains("status: 200; data: {}; meta:"), "{empty}");
    }

    #[test]
    fn multipart_response_documents_the_undefined_part_mapping_it_chose() {
        let closed = multipart_response_document(json!({
            "type": "object",
            "additionalProperties": false,
            "properties": { "readme": { "type": "string" } }
        }));
        let (closed, _) = emit_operation_with_documentation(closed, "getbundle", true);
        assert!(
            closed.contains(
                "- response 200 multipart/form-data: each part maps to the property named by its Content-Disposition name. A part naming no declared property is kept even though the schema forbids it;"
            ),
            "{closed}"
        );
        assert!(
            closed.contains("a repeated name is collected into an array property and rejected for any other property; a binary part decodes to Uint8Array. Part filenames and per-part headers are not surfaced."),
            "{closed}"
        );

        let open = multipart_response_document(json!({ "type": "object" }));
        let (open, _) = emit_operation_with_documentation(open, "getbundle", true);
        assert!(
            open.contains("A part naming no declared property is kept; a declared property"),
            "{open}"
        );
    }

    #[test]
    fn multipart_response_shares_a_status_with_a_json_entry_and_narrows_on_content_type() {
        let document = json!({
            "openapi": "3.0.3",
            "info": { "title": "t", "version": "1" },
            "components": { "schemas": { "Manifest": { "type": "object", "properties": { "name": { "type": "string" } } } } },
            "paths": {
                "/mixed": {
                    "get": {
                        "operationId": "getmixed",
                        "responses": {
                            "200": {
                                "description": "ok",
                                "content": {
                                    "application/json": { "schema": { "$ref": "#/components/schemas/Manifest" } },
                                    "multipart/form-data": {
                                        "schema": {
                                            "type": "object",
                                            "additionalProperties": false,
                                            "properties": {
                                                "manifest": { "$ref": "#/components/schemas/Manifest" },
                                                "archive": { "type": "string", "format": "binary" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        });
        let (actual, diagnostics) = emit_operation(document, "getmixed");
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");

        assert!(
            actual.contains("contentType: \"multipart/form-data\""),
            "{actual}"
        );
        assert!(
            actual.contains("manifest?: Manifest;\n    archive?: Uint8Array;\n  }"),
            "{actual}"
        );
        // The binary part never names its schema, so only the JSON-rendered part imports a
        // component type.
        assert!(
            actual
                .contains("import type { Manifest } from \"../../types/components/manifest.js\";"),
            "{actual}"
        );
    }

    #[test]
    fn a_client_without_a_multipart_response_carries_no_decoder() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": { "/ping": { "get": {
                "operationId": "ping",
                "responses": { "200": { "description": "ok", "content": { "application/json": { "schema": { "type": "object" } } } } }
            } } }
        });
        let (files, diagnostics) = emit_all_client_files(&document);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");

        assert!(!operation_file(&files, "ping").contains("decodeMultipartResponse"));
        // The plan types stay in the always-emitted core region (transport.ts type-imports them),
        // but the decoder itself — the only part with a runtime cost — is gone.
        let serialize = runtime_file(&files, "serialize.ts");
        assert!(!serialize.contains("export function decodeMultipartResponse"));
        assert!(!serialize.contains("Content-Disposition has no name parameter"));
        assert!(serialize.contains("export type MultipartResponsePlan"));
    }

    fn string_schema(format: Option<&str>) -> SchemaNode {
        SchemaNode::Primitive {
            ty: PrimitiveType::String,
            format: format.map(str::to_owned),
            enum_values: None,
            const_value: None,
            meta: SchemaMeta::default(),
        }
    }

    fn object_schema() -> SchemaNode {
        SchemaNode::Object {
            properties: Vec::new(),
            additional_properties: AdditionalProperties::Allowed(None),
            dependent_required: Vec::new(),
            finite: None,
            extra_required: Vec::new(),
            meta: SchemaMeta::default(),
        }
    }

    fn content_field(
        name: &str,
        schema: SchemaNode,
        media: PartMediaPlan,
        wrapper: FieldWrapperPlan,
    ) -> FormFieldPlan {
        FormFieldPlan {
            name: name.to_owned(),
            required: true,
            schema,
            serialization: FieldSerializationPlan::Content {
                media,
                encoding_source: None,
                json_aliases: Vec::new(),
                text_arms: crate::client_model::TextArmValue::Schema,
            },
            wrapper,
            position: PartPosition::ByName,
            nested: None,
            value_type: PartValueType::Schema,
            scalar: None,
            scalar_literals: Vec::new(),
            decoded: crate::client_model::PartDecodedType::Schema,
            source: SourceRef::default(),
        }
    }

    fn style_field(name: &str, schema: SchemaNode) -> FormFieldPlan {
        FormFieldPlan {
            name: name.to_owned(),
            required: false,
            schema,
            serialization: FieldSerializationPlan::Style {
                style: ParamStyle::DeepObject,
                explode: false,
                allow_reserved: true,
                encoding_source: SourceRef::default(),
            },
            wrapper: FieldWrapperPlan {
                wrapped: false,
                content_type_literal: true,
                filename: false,
            },
            position: PartPosition::ByName,
            nested: None,
            value_type: PartValueType::Schema,
            scalar: None,
            scalar_literals: Vec::new(),
            decoded: crate::client_model::PartDecodedType::Schema,
            source: SourceRef::default(),
        }
    }

    fn response_plan(
        match_key: &str,
        kind: ResponseMatchKind,
        payload: PayloadDisposition,
        media: Vec<ResponseMediaPlan>,
        content_type_discriminated: bool,
    ) -> ResponsePlan {
        ResponsePlan {
            match_key: match_key.to_owned(),
            kind,
            media,
            payload,
            content_type_discriminated,
            has_headers: false,
            source: SourceRef::default(),
        }
    }

    fn response_media(media: &str, decoder: DecoderClass) -> ResponseMediaPlan {
        ResponseMediaPlan {
            media: media.to_owned(),
            content_type: media.to_owned(),
            range_kind: MediaRangeKind::Concrete,
            decoder,
            multipart: None,
            event_id: None,
            schema: string_schema(None),
            streaming_marked: false,
            source: SourceRef::default(),
        }
    }

    #[test]
    fn scalar_descriptor_renderers_cover_every_mapping() {
        for helper in HelperId::ALL {
            assert!(!helper.region_id().is_empty());
            assert!(helper_export_name(helper).starts_with("serialize"));
            assert_eq!(
                helper.is_content_json(),
                helper_export_name(helper).starts_with("serializeContentJson"),
            );
        }
        for (group, expected) in [
            (ParamLocation::Path.into(), "path"),
            (ParamLocation::Query.into(), "query"),
            (ParamLocation::Header.into(), "header"),
            (ParamLocation::Cookie.into(), "cookie"),
            (crate::emit::ParameterGroup::Querystring, "querystring"),
        ] {
            assert_eq!(crate::emit::parameter_group_name(group), expected);
        }
        for (style, expected) in [
            (ParamStyle::Form, "form"),
            (ParamStyle::Simple, "simple"),
            (ParamStyle::Label, "label"),
            (ParamStyle::Matrix, "matrix"),
            (ParamStyle::SpaceDelimited, "spaceDelimited"),
            (ParamStyle::PipeDelimited, "pipeDelimited"),
            (ParamStyle::DeepObject, "deepObject"),
            (ParamStyle::Cookie, "cookie"),
        ] {
            assert_eq!(style_name(style), expected);
        }
        assert_eq!(decoder_name(DecoderClass::Json), "json");
        assert_eq!(decoder_name(DecoderClass::Text), "text");
        assert_eq!(decoder_name(DecoderClass::Binary), "binary");
        assert_eq!(
            media_payload(&PartMediaPlan {
                values: vec!["application/cbor".to_owned()],
                payloads: vec![PayloadKind::Binary],
                all_concrete: true,
                binary_upload: false,
                declared: true,
                caller_boundary: Vec::new(),
            }),
            "binary"
        );
        // A parameterized media essence classifies by its base type: `application/json;
        // charset=utf-8` is JSON, not the schema-shape fallback. A multipart content field carries
        // this straight into the descriptor's `payload`.
        let json_charset = PartMediaPlan {
            values: vec!["application/json; charset=utf-8".to_owned()],
            payloads: vec![PayloadKind::Json],
            all_concrete: true,
            binary_upload: false,
            declared: true,
            caller_boundary: Vec::new(),
        };
        assert_eq!(media_payload(&json_charset), "json");
        assert_eq!(
            field_payload(&content_field(
                "meta",
                object_schema(),
                json_charset,
                FieldWrapperPlan {
                    wrapped: false,
                    content_type_literal: true,
                    filename: false,
                },
            )),
            "json"
        );
        // A binary payload remains binary independently of its media type metadata.
        assert_eq!(
            media_payload(&PartMediaPlan {
                values: vec!["application/octet-stream".to_owned()],
                payloads: vec![PayloadKind::Binary],
                all_concrete: true,
                binary_upload: true,
                declared: false,
                caller_boundary: Vec::new(),
            }),
            "binary"
        );
        for decoder in [
            DecoderClass::Streaming(crate::response_media::StreamKind::Sse),
            DecoderClass::Streaming(crate::response_media::StreamKind::Raw),
            DecoderClass::Xml,
            DecoderClass::Multipart,
            DecoderClass::MultipartUnnamed,
        ] {
            assert!(std::panic::catch_unwind(|| decoder_name(decoder)).is_err());
        }

        let mut rendered = String::new();
        write_base_url(&mut rendered, &BaseUrlPlan::Runtime);
        write_base_url(
            &mut rendered,
            &BaseUrlPlan::Literal {
                value: "https://literal.example".to_owned(),
            },
        );
        write_base_url(
            &mut rendered,
            &BaseUrlPlan::Server {
                index: 1,
                servers: vec![ServerEntry {
                    url: "https://{region}.example".to_owned(),
                    variables: vec![(
                        "region".to_owned(),
                        ServerVariable {
                            default: "eu".to_owned(),
                            enum_values: vec!["eu".to_owned()],
                        },
                    )],
                    source: SourceRef::default(),
                }],
            },
        );
        assert!(rendered.contains("server"));
        assert!(rendered.contains("region"));
    }

    #[test]
    fn relative_server_url_is_written_verbatim() {
        let mut rendered = String::new();
        write_base_url(
            &mut rendered,
            &BaseUrlPlan::Server {
                index: 0,
                servers: vec![ServerEntry {
                    url: "/api/{version}/".to_owned(),
                    variables: vec![(
                        "version".to_owned(),
                        ServerVariable {
                            default: "v2".to_owned(),
                            enum_values: Vec::new(),
                        },
                    )],
                    source: SourceRef::default(),
                }],
            },
        );

        assert_eq!(
            rendered,
            "{ kind: \"server\", index: 0, servers: [{ url: \"/api/{version}/\", variables: [[\"version\", \"v2\"]] }] }"
        );
    }

    #[test]
    fn input_member_uses_nested_parameter_access() {
        for (location, expected) in [
            (ParamLocation::Path, "input.path?.petId"),
            (ParamLocation::Query, "input.query?.petId"),
            (ParamLocation::Header, "input.header?.petId"),
            (ParamLocation::Cookie, "input.cookie?.petId"),
        ] {
            assert_eq!(
                input_member(
                    InputMember::Parameter {
                        location,
                        name: "petId",
                    },
                    "input"
                ),
                expected
            );
        }
        assert_eq!(
            input_member(
                InputMember::Parameter {
                    location: ParamLocation::Path,
                    name: "pet-id",
                },
                "input"
            ),
            "input.path?.[\"pet-id\"]"
        );
        assert_eq!(input_member(InputMember::Body, "input"), "input.body");
        assert_eq!(input_member(InputMember::Body, "wire"), "wire.body");
    }

    #[test]
    fn fetch_default_renderer_covers_every_wire_value() {
        let credentials = [
            CredentialsMode::Omit,
            CredentialsMode::SameOrigin,
            CredentialsMode::Include,
        ];
        let caches = [
            CacheMode::Default,
            CacheMode::NoStore,
            CacheMode::Reload,
            CacheMode::NoCache,
            CacheMode::ForceCache,
            CacheMode::OnlyIfCached,
        ];
        let redirects = [
            RedirectMode::Follow,
            RedirectMode::Error,
            RedirectMode::Manual,
        ];
        let referrers = [
            ReferrerPolicyValue::NoReferrer,
            ReferrerPolicyValue::NoReferrerWhenDowngrade,
            ReferrerPolicyValue::SameOrigin,
            ReferrerPolicyValue::Origin,
            ReferrerPolicyValue::StrictOrigin,
            ReferrerPolicyValue::OriginWhenCrossOrigin,
            ReferrerPolicyValue::StrictOriginWhenCrossOrigin,
            ReferrerPolicyValue::UnsafeUrl,
        ];
        let modes = [
            RequestModeValue::Cors,
            RequestModeValue::NoCors,
            RequestModeValue::SameOrigin,
        ];
        for value in credentials {
            let mut output = String::new();
            write_fetch_defaults(
                &mut output,
                &FetchDefaults {
                    credentials: Some(value),
                    ..FetchDefaults::default()
                },
            );
            assert!(output.contains("credentials"));
        }
        for value in caches {
            let mut output = String::new();
            write_fetch_defaults(
                &mut output,
                &FetchDefaults {
                    cache: Some(value),
                    ..FetchDefaults::default()
                },
            );
            assert!(output.contains("cache"));
        }
        for value in redirects {
            let mut output = String::new();
            write_fetch_defaults(
                &mut output,
                &FetchDefaults {
                    redirect: Some(value),
                    ..FetchDefaults::default()
                },
            );
            assert!(output.contains("redirect"));
        }
        for value in referrers {
            let mut output = String::new();
            write_fetch_defaults(
                &mut output,
                &FetchDefaults {
                    referrer_policy: Some(value),
                    ..FetchDefaults::default()
                },
            );
            assert!(output.contains("referrerPolicy"));
        }
        for value in modes {
            let mut output = String::new();
            write_fetch_defaults(
                &mut output,
                &FetchDefaults {
                    mode: Some(value),
                    ..FetchDefaults::default()
                },
            );
            assert!(output.contains("mode"));
        }
        for value in [false, true] {
            let mut output = String::new();
            write_fetch_defaults(
                &mut output,
                &FetchDefaults {
                    keepalive: Some(value),
                    ..FetchDefaults::default()
                },
            );
            assert!(output.contains(&value.to_string()));
        }
    }

    /// Every string tag the shared phase-failure unions occupy, plus the `unmatched` arm's own tag.
    /// A declared response key that rendered to one of these would silently merge two unrelated arms,
    /// so the disjointness is pinned by test rather than left to the shape of the key grammar.
    const RESERVED_OUTCOMES: [&str; 16] = [
        "unmatched",
        "auth",
        "aborted",
        "timeout",
        "network",
        "request-encode",
        "request-validation",
        "request-transform",
        "request-middleware",
        "cookie-params-unsendable",
        "response-aborted",
        "response-timeout",
        "response-decode",
        "response-validation",
        "response-transform",
        "response-middleware",
    ];

    /// A renderer over an empty document: enough for the result-type tests, whose payload types
    /// come from inline schemas rather than from named components.
    fn probe_analyzed() -> (TempDir, Analyzed, ResolvedConfig) {
        let (temporary, analyzed, config, _) = analyzed(&json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "paths": {}
        }));
        (temporary, analyzed, config)
    }

    #[test]
    fn the_declared_outcome_space_is_disjoint_from_every_reserved_tag() {
        // Two guards. First: the reserved list is the one the runtime actually declares — parsed
        // out of the embedded result.ts rather than restated, so a new failure tag cannot land
        // there without landing here. Second: no response key the parser admits can render to a
        // reserved tag, over the whole admitted key grammar (every exact status and every range).
        let runtime = include_str!("../../runtime/result.ts");
        let declared = runtime
            .match_indices("outcome: '")
            .map(|(index, marker)| {
                let rest = &runtime[index + marker.len()..];
                &rest[..rest.find('\'').expect("unterminated outcome literal")]
            })
            .collect::<BTreeSet<_>>();
        let reserved = RESERVED_OUTCOMES.into_iter().collect::<BTreeSet<_>>();
        // `unmatched` is emitted by the client, not declared in result.ts, so it is the one
        // reserved tag the runtime scan cannot see.
        assert_eq!(
            declared,
            reserved
                .iter()
                .copied()
                .filter(|tag| *tag != "unmatched")
                .collect::<BTreeSet<_>>()
        );

        let mut keys = vec!["default".to_owned()];
        for lead in '1'..='5' {
            keys.push(format!("{lead}XX"));
            for status in 0..100 {
                keys.push(format!("{lead}{status:02}"));
            }
        }
        for key in keys {
            let kind = if key == "default" {
                ResponseMatchKind::Default
            } else if key.ends_with("XX") {
                ResponseMatchKind::Range
            } else {
                ResponseMatchKind::Exact
            };
            let plan = response_plan(&key, kind, PayloadDisposition::NoPayload, Vec::new(), false);
            let rendered = outcome_literal(&plan);
            for tag in RESERVED_OUTCOMES {
                assert_ne!(rendered, render_ts_string(tag), "{key} collides with {tag}");
            }
            // An exact key renders as a bare number literal, everything else as a quoted string —
            // the two families cannot overlap even before the tag comparison above.
            assert_eq!(rendered.starts_with('"'), kind != ResponseMatchKind::Exact);
        }
    }

    #[test]
    fn result_renderer_covers_range_default_and_discriminated_media() {
        let responses = vec![
            response_plan(
                "100",
                ResponseMatchKind::Exact,
                PayloadDisposition::NoPayload,
                Vec::new(),
                false,
            ),
            response_plan(
                "404",
                ResponseMatchKind::Exact,
                PayloadDisposition::Payload,
                vec![response_media("application/json", DecoderClass::Json)],
                false,
            ),
            response_plan(
                "2XX",
                ResponseMatchKind::Range,
                PayloadDisposition::StaticBodyless,
                Vec::new(),
                false,
            ),
            response_plan(
                "4XX",
                ResponseMatchKind::Range,
                PayloadDisposition::NoPayload,
                Vec::new(),
                false,
            ),
            response_plan(
                "default",
                ResponseMatchKind::Default,
                PayloadDisposition::Payload,
                vec![
                    response_media("text/plain", DecoderClass::Text),
                    response_media("application/octet-stream", DecoderClass::Binary),
                ],
                true,
            ),
        ];
        let plan = OperationPlan {
            operation_index: 0,
            param_plans: Vec::new(),
            querystring_plan: None,
            body_plan: None,
            response_table: responses,
            accept: None,
            base_url: BaseUrlPlan::Runtime,
            auth_plan: Vec::new(),
            credential_headers: Vec::new(),
            credential_cookies: Vec::new(),
        };
        let (_temporary, analyzed, config) = probe_analyzed();
        let mut sink = DiagnosticSink::new();
        let mut registrar = Registrar::new(&mut sink);
        let model = EmissionModel::new(&analyzed, &config, "digest".to_owned(), &mut registrar);
        let renderer = TypesEmitter::new(&model);
        let arms = response_result_arms(&renderer, &plan, "Probe", &[], false);
        let output = render_result_type(&arms, &plan, "Probe", "");
        assert!(output.contains(
            "outcome: 100; ok: false; status: 100; error: undefined; meta: ResponseMeta"
        ));
        assert!(output.contains("outcome: \"2XX\"; ok: true; status: number; data: undefined"));
        assert!(output.contains("contentType: \"text/plain\""));
        assert!(output.contains("outcome: \"default\"; ok: false"));
        // The declared-key space is what ResponsePhaseFailure is instantiated over: exact keys as
        // number literals, range and default keys as strings, so the two families stay disjoint.
        assert!(output.contains(
            "| ResponsePhaseFailure<100 | 404 | \"2XX\" | \"4XX\" | \"default\">\n  | RequestPhaseFailure;\n"
        ));
        // The discriminated `default` branch contributes one envelope per media entry, each typed
        // to that entry's own schema (text/plain → string, application/octet-stream → unknown),
        // not one status-wide alias repeated.
        assert_eq!(
            successful_envelope_union(&arms),
            "{ data: undefined; meta: ResponseMeta } | { data: string; meta: ResponseMeta } | { data: unknown; meta: ResponseMeta }"
        );

        let empty = OperationPlan {
            response_table: Vec::new(),
            ..plan
        };
        let empty_arms = response_result_arms(&renderer, &empty, "Empty", &[], false);
        let output = render_result_type(&empty_arms, &empty, "Empty", "");
        assert!(output.contains("| ResponsePhaseFailure<never>\n  | RequestPhaseFailure;\n"));
        assert_eq!(successful_envelope_union(&empty_arms), "never");
    }

    #[test]
    fn a_component_shadowing_a_client_declaration_imports_under_an_alias() {
        // The client module declares `ReadpetInput`; a component of that name reaches it through a
        // content-discriminated arm, which renders the component directly instead of the
        // status-wide alias. Unaliased, the import and the declaration collide.
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/pet": {
                    "get": {
                        "operationId": "readpet",
                        "responses": {
                            "200": {
                                "description": "ok",
                                "content": {
                                    "application/json": { "schema": { "$ref": "#/components/schemas/ReadpetInput" } },
                                    "text/plain": { "schema": { "type": "string" } }
                                }
                            }
                        }
                    }
                }
            },
            "components": {
                "schemas": {
                    "ReadpetInput": { "type": "object", "properties": { "id": { "type": "string" } }, "required": ["id"] }
                }
            }
        });
        let (content, diagnostics) = emit_operation(document, "readpet");
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert!(
            content.contains(
                "import type { ReadpetInput as ReadpetInputBody } from \"../../types/components/readpetinput.js\";"
            ),
            "{content}"
        );
        assert!(
            content.contains("data: ReadpetInputBody; contentType: \"application/json\""),
            "{content}"
        );
        assert!(
            content.contains("export type ReadpetInput = {"),
            "{content}"
        );
    }

    #[test]
    fn a_client_alias_that_is_itself_imported_is_a_fatal_collision() {
        // `ReadpetInput` is shadowed by the module's own declaration, and the replacement name
        // `ReadpetInputBody` is a component this module already imports — no local rename is left.
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/pet": {
                    "get": {
                        "operationId": "readpet",
                        "responses": {
                            "200": {
                                "description": "ok",
                                "content": {
                                    "application/json": { "schema": { "$ref": "#/components/schemas/ReadpetInput" } },
                                    "text/plain": { "schema": { "type": "string" } }
                                }
                            },
                            "400": {
                                "description": "bad",
                                "content": {
                                    "application/json": { "schema": { "$ref": "#/components/schemas/ReadpetInputBody" } },
                                    "text/plain": { "schema": { "type": "string" } }
                                }
                            }
                        }
                    }
                }
            },
            "components": {
                "schemas": {
                    "ReadpetInput": { "type": "object", "properties": { "id": { "type": "string" } } },
                    "ReadpetInputBody": { "type": "object", "properties": { "detail": { "type": "string" } } }
                }
            }
        });
        let (_, diagnostics) = emit_operation(document, "readpet");
        let flagged = diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "OASTS4102")
            .expect("alias collision diagnostic");
        assert_eq!(flagged.severity, Severity::Error);
        assert!(flagged.message.contains("ReadpetInputBody"));
    }

    #[test]
    fn each_declared_media_entry_carries_its_own_payload_type() {
        // A 200 declaring an object JSON body beside a text body emits two arms with *different*
        // data types — the bug this replaces handed both arms the same status-wide union.
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/pet": {
                    "get": {
                        "operationId": "readpet",
                        "responses": {
                            "200": {
                                "description": "ok",
                                "content": {
                                    "application/json": { "schema": { "$ref": "#/components/schemas/Pet" } },
                                    "text/plain": { "schema": { "type": "string" } }
                                }
                            }
                        }
                    }
                }
            },
            "components": {
                "schemas": {
                    "Pet": { "type": "object", "properties": { "id": { "type": "string" } }, "required": ["id"] }
                }
            }
        });
        let (content, diagnostics) = emit_operation(document, "readpet");
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert!(
            content.contains(
                "export type ReadpetResult =\n  | { outcome: 200; ok: true; status: 200; data: Pet; contentType: \"application/json\"; meta: ResponseMeta }\n  | { outcome: 200; ok: true; status: 200; data: string; contentType: \"text/plain\"; meta: ResponseMeta }\n"
            ),
            "{content}"
        );
        // The per-entry schema reference imports from the component module; the status-wide alias
        // has no reader left, so it is not imported at all.
        assert!(content.contains("import type { Pet } from \"../../types/components/pet.js\";"));
        assert!(!content.contains("ReadpetResponse200"), "{content}");
        // The orThrow envelope follows the same split.
        assert!(
            content.contains(
                "Promise<{ data: Pet; meta: ResponseMeta } | { data: string; meta: ResponseMeta }>"
            ),
            "{content}"
        );
    }

    #[test]
    fn a_result_arm_indents_its_inline_payload_to_the_arm_column() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/thing": {
                    "get": {
                        "operationId": "getThing",
                        "responses": {
                            "200": {
                                "description": "ok",
                                "content": {
                                    "application/json": {
                                        "schema": {
                                            "type": "object",
                                            "required": ["id"],
                                            "properties": {
                                                "id": { "type": "string" },
                                                "nested": {
                                                    "type": "object",
                                                    "properties": {
                                                        "deep": { "type": "string" }
                                                    }
                                                }
                                            }
                                        }
                                    },
                                    "text/plain": { "schema": { "type": "string" } }
                                }
                            }
                        }
                    }
                }
            }
        });
        let (content, diagnostics) = emit_operation(document, "getthing");
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let start = content
            .find("export type GetThingResult =")
            .expect("result declaration");
        let end = content[start..]
            .find("\n\nexport type GetThingCallArgs")
            .expect("call args declaration");
        assert_eq!(
            &content[start..start + end],
            concat!(
                "export type GetThingResult =\n",
                "  | { outcome: 200; ok: true; status: 200; data: {\n",
                "    id: string;\n",
                "    nested?: {\n",
                "      deep?: string;\n",
                "    };\n",
                "  }; contentType: \"application/json\"; meta: ResponseMeta }\n",
                "  | { outcome: 200; ok: true; status: 200; data: string; contentType: \"text/plain\"; meta: ResponseMeta }\n",
                "  | { outcome: \"unmatched\"; ok: false; status: number; error: UnknownHttpError; meta: ResponseMeta }\n",
                "  | ResponsePhaseFailure<200>\n",
                "  | RequestPhaseFailure;",
            )
        );
    }

    #[test]
    fn a_discriminated_default_branch_emits_four_arms() {
        // `default` spans both outcomes and this one declares two media entries, so it is 2 x 2 —
        // not the two arms a status-keyed branch would produce.
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/thing": {
                    "get": {
                        "operationId": "readthing",
                        "responses": {
                            "default": {
                                "description": "any",
                                "content": {
                                    "application/json": { "schema": { "type": "object", "properties": { "code": { "type": "integer" } } } },
                                    "text/plain": { "schema": { "type": "string" } }
                                }
                            }
                        }
                    }
                }
            }
        });
        let (content, diagnostics) = emit_operation(document, "readthing");
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert!(
            content.contains(
                "export type ReadthingResult =\n  | { outcome: \"default\"; ok: true; status: number; data: {\n    code?: number;\n  }; contentType: \"application/json\"; meta: ResponseMeta }\n  | { outcome: \"default\"; ok: false; status: number; error: {\n    code?: number;\n  }; contentType: \"application/json\"; meta: ResponseMeta }\n  | { outcome: \"default\"; ok: true; status: number; data: string; contentType: \"text/plain\"; meta: ResponseMeta }\n  | { outcome: \"default\"; ok: false; status: number; error: string; contentType: \"text/plain\"; meta: ResponseMeta }\n"
            ),
            "{content}"
        );
    }

    #[test]
    fn a_sole_media_range_is_discriminated_and_typed_by_its_essence() {
        // One declared key that is a range is content-type-discriminated even though there is only
        // one entry, and `text/*` types as string.
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/note": {
                    "get": {
                        "operationId": "readnote",
                        "responses": {
                            "200": {
                                "description": "ok",
                                "content": { "text/*": { "schema": { "type": "string" } } }
                            }
                        }
                    }
                }
            }
        });
        let (content, diagnostics) = emit_operation(document, "readnote");
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert!(
            content.contains(
                "export type ReadnoteResult =\n  | { outcome: 200; ok: true; status: 200; data: string; contentType: \"text/*\"; meta: ResponseMeta }\n"
            ),
            "{content}"
        );
    }

    #[test]
    fn bodyless_multi_media_response_snapshot() {
        let plan = OperationPlan {
            operation_index: 0,
            param_plans: Vec::new(),
            querystring_plan: None,
            body_plan: None,
            response_table: vec![response_plan(
                "200",
                ResponseMatchKind::Exact,
                PayloadDisposition::StaticBodyless,
                vec![
                    response_media("application/json", DecoderClass::Json),
                    response_media("text/plain", DecoderClass::Text),
                ],
                true,
            )],
            accept: None,
            base_url: BaseUrlPlan::Runtime,
            auth_plan: Vec::new(),
            credential_headers: Vec::new(),
            credential_cookies: Vec::new(),
        };
        let (_temporary, analyzed, config) = probe_analyzed();
        let mut sink = DiagnosticSink::new();
        let mut registrar = Registrar::new(&mut sink);
        let model = EmissionModel::new(&analyzed, &config, "digest".to_owned(), &mut registrar);
        let renderer = TypesEmitter::new(&model);
        let actual = render_result_type(
            &response_result_arms(&renderer, &plan, "HeadHealth", &[], false),
            &plan,
            "HeadHealth",
            "",
        );
        let expected = "export type HeadHealthResult =\n  | { outcome: 200; ok: true; status: 200; data: undefined; meta: ResponseMeta }\n  | { outcome: \"unmatched\"; ok: false; status: number; error: UnknownHttpError; meta: ResponseMeta }\n  | ResponsePhaseFailure<200>\n  | RequestPhaseFailure;\n";
        assert_eq!(actual, expected);
    }

    /// The import clause is written by walking `TRANSPORT_VALUE_IMPORTS` in place, so the table's
    /// own order IS the emitted order — an out-of-order entry would silently produce an unsorted
    /// import line. The two kernel entry points are named literally at the call site, so their
    /// lookups have to keep resolving.
    #[test]
    fn transport_value_imports_are_sorted() {
        let mut sorted = TRANSPORT_VALUE_IMPORTS;
        sorted.sort_unstable();
        assert_eq!(sorted, TRANSPORT_VALUE_IMPORTS);
        for name in ["execute", "executeOrThrow"] {
            assert_eq!(TRANSPORT_VALUE_IMPORTS[transport_import_index(name)], name);
        }
    }

    /// By name an array field is one wrapped part per element, so its wrapper body renders the element; a positional part carries the whole array once.
    #[test]
    fn a_positional_form_field_renders_its_whole_array_once() {
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "test", "version": "1" },
            "paths": {}
        });
        let (_temp, analyzed, config, _source_tuples) = analyzed(&document);
        let mut sink = DiagnosticSink::new();
        let mut registrar = Registrar::new(&mut sink);
        let model = EmissionModel::new(&analyzed, &config, "digest".to_owned(), &mut registrar);
        let tags = SchemaNode::Array {
            items: Box::new(string_schema(None)),
            finite: None,
            meta: SchemaMeta::default(),
        };
        let field = |position| FormFieldPlan {
            position,
            ..content_field(
                "tags",
                tags.clone(),
                PartMediaPlan {
                    values: vec!["application/json".to_owned(), "text/csv".to_owned()],
                    payloads: vec![PayloadKind::Json, PayloadKind::Text],
                    all_concrete: true,
                    binary_upload: false,
                    declared: true,
                    caller_boundary: Vec::new(),
                },
                FieldWrapperPlan {
                    wrapped: true,
                    content_type_literal: true,
                    filename: false,
                },
            )
        };
        let by_name = field(PartPosition::ByName);
        let by_position = field(PartPosition::ByPosition);
        let rendered = |field| {
            let rendered = form_field_render_schema(&model, field);
            (rendered.schema.cloned(), rendered.repeated)
        };
        assert_eq!(rendered(&by_name), (Some(string_schema(None)), true));
        assert_eq!(rendered(&by_position), (Some(tags.clone()), false));
    }

    #[test]
    fn form_and_body_renderers_cover_wrappers_headers_and_descriptor_shapes() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "paths": {},
            "components": {
                "schemas": {
                    "Items": { "type": "array", "items": { "type": "string" } }
                }
            }
        });
        let (_temp, analyzed, config, _source_tuples) = analyzed(&document);
        let source_id = analyzed.ir.schemas[0].source.source_id.clone();
        let items_target = SchemaRef {
            source_id,
            json_pointer: "/components/schemas/Items".to_owned(),
        };
        let items_ref = SchemaNode::Ref {
            target: items_target.clone(),
            meta: SchemaMeta::default(),
        };
        let selected = content_field(
            "selected",
            items_ref.clone(),
            PartMediaPlan {
                values: vec!["application/json".to_owned(), "application/cbor".to_owned()],
                payloads: vec![PayloadKind::Json, PayloadKind::Text],
                all_concrete: true,
                binary_upload: false,
                declared: true,
                caller_boundary: Vec::new(),
            },
            FieldWrapperPlan {
                wrapped: true,
                content_type_literal: true,
                filename: false,
            },
        );
        let wildcard = content_field(
            "wildcard",
            string_schema(None),
            PartMediaPlan {
                values: vec!["text/*".to_owned()],
                payloads: vec![PayloadKind::Text],
                all_concrete: false,
                binary_upload: false,
                declared: true,
                caller_boundary: Vec::new(),
            },
            FieldWrapperPlan {
                wrapped: true,
                content_type_literal: false,
                filename: true,
            },
        );
        let binary = content_field(
            "binary",
            string_schema(Some("binary")),
            PartMediaPlan {
                values: vec!["application/octet-stream".to_owned()],
                payloads: vec![PayloadKind::Binary],
                all_concrete: true,
                binary_upload: true,
                declared: false,
                caller_boundary: Vec::new(),
            },
            FieldWrapperPlan {
                wrapped: false,
                content_type_literal: true,
                filename: false,
            },
        );
        let encoded = content_field(
            "encoded",
            string_schema(None),
            PartMediaPlan {
                values: vec!["application/octet-stream".to_owned()],
                payloads: vec![PayloadKind::Text],
                all_concrete: true,
                binary_upload: false,
                declared: false,
                caller_boundary: Vec::new(),
            },
            FieldWrapperPlan {
                wrapped: false,
                content_type_literal: true,
                filename: false,
            },
        );
        let styled_object = style_field("styled", object_schema());
        let styled_binary = style_field("styledBinary", string_schema(Some("binary")));
        let styled_text = style_field("styledText", string_schema(None));
        let fields = vec![
            selected.clone(),
            wildcard.clone(),
            binary,
            encoded,
            styled_object,
            styled_binary,
            styled_text,
        ];

        let mut sink = DiagnosticSink::new();
        let mut registrar = Registrar::new(&mut sink);
        let model = EmissionModel::new(&analyzed, &config, "digest".to_owned(), &mut registrar);
        assert!(matches!(
            schema_array_items(&model, &items_ref, &mut HashSet::new()),
            Some(SchemaNode::Primitive {
                ty: PrimitiveType::String,
                ..
            })
        ));
        let mut visited: HashSet<_> = [(items_target.source_id, items_target.json_pointer)]
            .into_iter()
            .collect();
        assert!(schema_array_items(&model, &items_ref, &mut visited).is_none());
        assert!(
            schema_array_items(
                &model,
                &SchemaNode::Array {
                    items: Box::new(string_schema(None)),
                    finite: None,
                    meta: SchemaMeta::default(),
                },
                &mut HashSet::new()
            )
            .is_some()
        );
        assert!(schema_array_items(&model, &string_schema(None), &mut HashSet::new()).is_none());

        let arm = |media: String, plan| crate::client_model::BodyPlanArm {
            media,
            plan,
            source: SourceRef::default(),
        };
        let body = BodyPlan::ContentTypeDiscriminated {
            arms: vec![
                arm(
                    "multipart/form-data".to_owned(),
                    BodyPlan::Multipart {
                        media: "multipart/form-data".to_owned(),
                        fields: fields.clone(),
                        source: SourceRef::default(),
                    },
                ),
                arm(
                    "application/x-www-form-urlencoded".to_owned(),
                    BodyPlan::FormUrlencoded {
                        media: "application/x-www-form-urlencoded".to_owned(),
                        fields: vec![
                            content_field(
                                "profile",
                                object_schema(),
                                PartMediaPlan {
                                    values: vec!["application/json".to_owned()],
                                    payloads: vec![PayloadKind::Json],
                                    all_concrete: true,
                                    binary_upload: false,
                                    declared: false,
                                    caller_boundary: Vec::new(),
                                },
                                FieldWrapperPlan {
                                    wrapped: false,
                                    content_type_literal: true,
                                    filename: false,
                                },
                            ),
                            content_field(
                                "icon",
                                string_schema(None),
                                PartMediaPlan {
                                    values: vec!["image/png".to_owned(), "image/jpeg".to_owned()],
                                    payloads: vec![PayloadKind::Text, PayloadKind::Text],
                                    all_concrete: true,
                                    binary_upload: false,
                                    declared: true,
                                    caller_boundary: Vec::new(),
                                },
                                FieldWrapperPlan {
                                    wrapped: true,
                                    content_type_literal: true,
                                    filename: false,
                                },
                            ),
                            content_field(
                                "raw",
                                string_schema(Some("binary")),
                                PartMediaPlan {
                                    values: vec!["application/octet-stream".to_owned()],
                                    payloads: vec![PayloadKind::Binary],
                                    all_concrete: true,
                                    binary_upload: true,
                                    declared: false,
                                    caller_boundary: Vec::new(),
                                },
                                FieldWrapperPlan {
                                    wrapped: false,
                                    content_type_literal: true,
                                    filename: false,
                                },
                            ),
                            style_field("form", string_schema(None)),
                        ],
                        source: SourceRef::default(),
                    },
                ),
                arm(
                    "application/json".to_owned(),
                    BodyPlan::Json {
                        media: "application/json".to_owned(),
                        schema: Some(object_schema()),
                        source: SourceRef::default(),
                    },
                ),
                arm(
                    "text/plain".to_owned(),
                    BodyPlan::TopLevelText {
                        media: "text/plain".to_owned(),
                        schema: Some(string_schema(None)),
                        source: SourceRef::default(),
                    },
                ),
                arm(
                    "application/octet-stream".to_owned(),
                    BodyPlan::TopLevelBinary {
                        media: "application/octet-stream".to_owned(),
                        schema: Some(string_schema(Some("binary"))),
                        source: SourceRef::default(),
                    },
                ),
            ],
            all_concrete: false,
        };
        assert!(body_uses_json_alias(&body));
        assert!(!body_uses_json_alias(&BodyPlan::Multipart {
            media: "multipart/form-data".to_owned(),
            fields: Vec::new(),
            source: SourceRef::default(),
        }));

        {
            let renderer = TypesEmitter::new(&model);
            let input =
                render_body_input(&renderer, &body, "Probe", 2, TypeAxis::Application, false);
            assert!(input.contains("contentType: string"));
            assert!(input.contains("filename?: string"));
            assert!(input.contains("Blob | File"));
            assert!(input.contains("encoded: string"));
            assert!(!input.contains("Items"));
            let mut imports = BTreeMap::new();
            collect_body_imports(&renderer, &body, TypeAxis::Application, &mut imports);
            let mut import_text = String::new();
            write_component_imports(
                &mut import_text,
                imports,
                &HashMap::new(),
                ".js",
                "client/operations/getpet.ts",
                "types",
            );
            assert!(import_text.is_empty(), "{import_text}");
        }
        let mut descriptor = String::new();
        write_body_descriptor(&mut descriptor, &model, &body, 2, &[]);
        assert!(descriptor.contains("discriminatedBody("));
        assert!(descriptor.contains("urlencodedBody(\"application/x-www-form-urlencoded\", ["));
        // The runtime multipart field plan carries no Content-Transfer-Encoding, so the descriptor
        // must emit neither the `cte:` key nor a header literal for it.
        assert!(!descriptor.contains("cte:"));
        assert!(!descriptor.contains("Content-Transfer-Encoding"));
        assert!(descriptor.contains("payload: \"json\""));
        assert!(descriptor.contains("payload: \"binary\""));
        assert!(descriptor.contains("payload: \"text\""));
        assert!(descriptor.contains(
            "{ name: \"encoded\", required: true, repeated: false, wrapper: false, payload: \"text\", contentType: { kind: \"fixed\", value: \"application/octet-stream\" }, filename: false }"
        ));
        // Urlencoded content fields: unwrapped fixed-json emits payloads only; a wrapped selected
        // field emits the admitted media list and per-media payload kinds; the Style arm is intact.
        assert!(descriptor.contains("{ name: \"profile\", required: true, payloads: [\"json\"] }"));
        assert!(descriptor.contains(
            "contentType: { kind: \"selected\", admitted: [\"image/png\", \"image/jpeg\"]"
        ));
        assert!(descriptor.contains("payloads: [\"text\", \"text\"]"));
        // The wrapped multipart `selected` field admits two media with heterogeneous payload kinds,
        // so its descriptor carries the index-aligned payloads array alongside the single `payload`.
        assert!(descriptor.contains(
            "contentType: { kind: \"selected\", admitted: [\"application/json\", \"application/cbor\"] }, payloads: [\"json\", \"text\"]"
        ));
        // An urlencoded field whose default media classifies as a binary upload (`PayloadKind::
        // Binary`) still renders through the same `payloads` array as the other content kinds.
        assert!(descriptor.contains("{ name: \"raw\", required: true, payloads: [\"binary\"] }"));
        assert!(descriptor.contains("style: \"deepObject\""));
    }

    #[test]
    fn client_emission_covers_optional_body_extension_and_missing_allocations() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "paths": {
                "/optional": {
                    "post": {
                        "operationId": "optionalBody",
                        "requestBody": {
                            "content": {
                                "text/plain": { "schema": { "type": "string" } }
                            }
                        }
                    }
                }
            }
        });
        let (_temp, analyzed, mut config, _source_tuples) =
            analyzed_with_options(&document, false, true);
        let mut sink = DiagnosticSink::new();
        let client = build_client_model(&analyzed, &config, &mut sink);
        config.emit.import_extension = "none".to_owned();
        let mut registrar = Registrar::new(&mut sink);
        let model = EmissionModel::new(&analyzed, &config, "digest".to_owned(), &mut registrar);
        let files = emit_client_from_model(&model, &mut registrar, &client);
        let operation = files
            .iter()
            .find(|file| file.relative_path.starts_with("client/operations/"))
            .expect("operation");
        assert!(operation.content.contains("body?: string"));
        assert!(operation.content.contains("from \"../../runtime/result\""));

        let mut sink = DiagnosticSink::new();
        let mut registrar = Registrar::new(&mut sink);
        let mut model = EmissionModel::new(&analyzed, &config, "digest".to_owned(), &mut registrar);
        model.operation_files[0] = None;
        let files = emit_client_from_model(&model, &mut registrar, &client);
        assert!(
            files
                .iter()
                .all(|file| !file.relative_path.starts_with("client/operations/"))
        );

        let mut without_names = analyzed.clone();
        without_names.operation_names.clear();
        let mut sink = DiagnosticSink::new();
        let mut registrar = Registrar::new(&mut sink);
        let model =
            EmissionModel::new(&without_names, &config, "digest".to_owned(), &mut registrar);
        let files = emit_client_from_model(&model, &mut registrar, &client);
        assert!(
            files
                .iter()
                .all(|file| !file.relative_path.starts_with("client/operations/"))
        );

        let empty_document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "paths": {}
        });
        let (_temp, empty_analyzed, aggregate_config, _source_tuples) =
            analyzed_with_aggregate(&empty_document, true);
        let mut sink = DiagnosticSink::new();
        let mut registrar = Registrar::new(&mut sink);
        let model = EmissionModel::new(
            &empty_analyzed,
            &aggregate_config,
            "digest".to_owned(),
            &mut registrar,
        );
        let files = emit_client_from_model(
            &model,
            &mut registrar,
            &ClientModel {
                operations: Vec::new(),
                base_url_required: false,
            },
        );
        assert!(
            files
                .iter()
                .any(|file| file.relative_path == "client/api.ts")
        );
    }

    #[test]
    fn descriptor_covers_parameter_and_response_flags() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "paths": {
                "/items": {
                    "get": {
                        "operationId": "descriptorProbe",
                        "parameters": [
                            {
                                "name": "id",
                                "in": "query",
                                "required": true,
                                "allowReserved": true,
                                "schema": { "type": "string" }
                            }
                        ],
                        "responses": { "204": { "description": "empty" } }
                    }
                }
            }
        });
        let (_temp, analyzed, config, _source_tuples) = analyzed(&document);
        let mut sink = DiagnosticSink::new();
        let client = build_client_model(&analyzed, &config, &mut sink);
        let mut plan = client.operations[0].clone();
        plan.base_url = BaseUrlPlan::Runtime;
        plan.response_table = vec![
            response_plan(
                "2XX",
                ResponseMatchKind::Range,
                PayloadDisposition::StaticBodyless,
                vec![response_media(
                    "application/octet-stream",
                    DecoderClass::Binary,
                )],
                true,
            ),
            response_plan(
                "default",
                ResponseMatchKind::Default,
                PayloadDisposition::NoPayload,
                vec![response_media("text/plain", DecoderClass::Text)],
                false,
            ),
        ];
        let mut registrar = Registrar::new(&mut sink);
        let model = EmissionModel::new(&analyzed, &config, "digest".to_owned(), &mut registrar);
        let mut output = String::new();
        write_descriptor(
            &mut output,
            &model,
            &analyzed.ir.operations[0],
            &plan,
            "descriptorProbe",
            DescriptorHooks {
                event_checks: &[],
                response_transforms: &[],
                slot_codecs: &[],
                part_codecs: &[],
            },
        );
        assert!(output.contains("allowReserved: true"));
        assert!(output.contains("bodyless: true"));
        assert!(output.contains("hasContentTypeDiscriminant: true"));
    }

    fn auth_scheme(name: &str, kind: AuthKind, scopes: &[&str]) -> AuthSchemeUse {
        AuthSchemeUse {
            name: name.to_owned(),
            kind,
            scopes: scopes.iter().map(|scope| (*scope).to_owned()).collect(),
        }
    }

    #[test]
    fn security_field_renders_representative_plans() {
        assert_eq!(security_field(&[]), "null");

        let or_with_scopes: Vec<AuthAlternative> = vec![
            vec![auth_scheme(
                "headerKey",
                AuthKind::ApiKeyHeader {
                    name: "X-Api-Key".to_owned(),
                },
                &[],
            )],
            vec![auth_scheme("oauthFlow", AuthKind::OAuth2, &["scope.a"])],
        ];
        assert_eq!(
            security_field(&or_with_scopes),
            "authAlternatives([\n    [{ name: \"headerKey\", apply: headerKeyCredential, param: \"X-Api-Key\", scopes: [] }],\n    [{ name: \"oauthFlow\", apply: bearerCredential, scopes: [\"scope.a\"] }],\n  ])"
        );

        let and_plan: Vec<AuthAlternative> = vec![vec![
            auth_scheme("basicAuth", AuthKind::Basic, &[]),
            auth_scheme(
                "headerKey",
                AuthKind::ApiKeyHeader {
                    name: "X-Api-Key".to_owned(),
                },
                &[],
            ),
        ]];
        assert_eq!(
            security_field(&and_plan),
            "authAlternatives([\n    [{ name: \"basicAuth\", apply: basicCredential, scopes: [] }, { name: \"headerKey\", apply: headerKeyCredential, param: \"X-Api-Key\", scopes: [] }],\n  ])"
        );

        let anonymous_included: Vec<AuthAlternative> = vec![
            vec![auth_scheme("bearerAuth", AuthKind::Bearer, &[])],
            vec![],
        ];
        assert_eq!(
            security_field(&anonymous_included),
            "authAlternatives([\n    [{ name: \"bearerAuth\", apply: bearerCredential, scopes: [] }],\n    [],\n  ])"
        );
    }

    #[test]
    fn generic_http_scheme_renders_credential_type_and_descriptor() {
        let plan = vec![vec![auth_scheme(
            "digestAuth",
            AuthKind::HttpScheme {
                scheme: "Digest".to_owned(),
            },
            &[],
        )]];
        assert_eq!(
            render_call_args(&plan, AuthEnforcement::Types, "Digest"),
            "type Req = [options: CallOptions & { auth: { readonly digestAuth: { credentials: string } } }];\nexport type DigestCallArgs<S extends string> = [string] extends [S] ? Req : [\"digestAuth\" & S] extends [never] ? Req : [options?: CallOptions];\n"
        );
        assert_eq!(
            security_field(&plan),
            "authAlternatives([\n    [{ name: \"digestAuth\", apply: httpSchemeCredential, scheme: \"Digest\", scopes: [] }],\n  ])"
        );
    }

    #[test]
    fn mutual_tls_renders_ambient_credential_descriptor_and_import() {
        let plan = vec![vec![auth_scheme("mtls", AuthKind::MutualTls, &[])]];
        assert_eq!(
            render_call_args(&plan, AuthEnforcement::Types, "MutualTls"),
            "type Req = [options: CallOptions & { auth: { readonly mtls: typeof AmbientClientCertificate } }];\nexport type MutualTlsCallArgs<S extends string> = [string] extends [S] ? Req : [\"mtls\" & S] extends [never] ? Req : [options?: CallOptions];\n"
        );
        assert_eq!(
            security_field(&plan),
            "authAlternatives([\n    [{ name: \"mtls\", apply: mutualTlsCredential, scopes: [] }],\n  ])"
        );

        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "components": {
                "securitySchemes": { "mtls": { "type": "mutualTLS" } }
            },
            "paths": {
                "/ping": {
                    "get": {
                        "operationId": "ping",
                        "security": [{ "mtls": [] }],
                        "responses": { "200": { "description": "ok" } }
                    }
                }
            }
        });
        let (actual, diagnostics) = emit_operation(document, "ping");
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert!(actual.contains(
            "import { authAlternatives, execute, executeOrThrow, mutualTlsCredential, type AmbientClientCertificate, type CallOptions, type OperationDescriptor, type Transport } from"
        ));
    }

    #[test]
    fn call_args_alias_types_mode() {
        // Single-member single-alternative: one named, S-independent `Req` tuple.
        let single_member: Vec<AuthAlternative> =
            vec![vec![auth_scheme("bearerAuth", AuthKind::Bearer, &[])]];
        assert_eq!(
            render_call_args(&single_member, AuthEnforcement::Types, "InheritedRootOnly"),
            "type Req = [options: CallOptions & { auth: { readonly bearerAuth: string } }];\nexport type InheritedRootOnlyCallArgs<S extends string> = [string] extends [S] ? Req : [\"bearerAuth\" & S] extends [never] ? Req : [options?: CallOptions];\n"
        );

        // Multi-alternative single-member each: `Req` is the union of both records; the chain nests
        // the second alternative's check in parentheses.
        let or_plan: Vec<AuthAlternative> = vec![
            vec![auth_scheme(
                "headerKey",
                AuthKind::ApiKeyHeader {
                    name: "X-Api-Key".to_owned(),
                },
                &[],
            )],
            vec![auth_scheme("oauthFlow", AuthKind::OAuth2, &["scope.a"])],
        ];
        assert_eq!(
            render_call_args(&or_plan, AuthEnforcement::Types, "OrHeaderOauth"),
            "type Req = [options: CallOptions & { auth: { readonly headerKey: string } | { readonly oauthFlow: string } }];\nexport type OrHeaderOauthCallArgs<S extends string> = [string] extends [S] ? Req : [\"headerKey\" & S] extends [never] ? ([\"oauthFlow\" & S] extends [never] ? Req : [options?: CallOptions]) : [options?: CallOptions];\n"
        );

        // AND (multi-member): the missing record depends on S, factored into `Missing<S>`.
        let and_plan: Vec<AuthAlternative> = vec![vec![
            auth_scheme("basicAuth", AuthKind::Basic, &[]),
            auth_scheme(
                "headerKey",
                AuthKind::ApiKeyHeader {
                    name: "X-Api-Key".to_owned(),
                },
                &[],
            ),
        ]];
        assert_eq!(
            render_call_args(&and_plan, AuthEnforcement::Types, "AndBasicHeader"),
            "type Missing<S extends string> = ([\"basicAuth\" & S] extends [never] ? { readonly basicAuth: BasicCredential } : { readonly basicAuth?: BasicCredential }) & ([\"headerKey\" & S] extends [never] ? { readonly headerKey: string } : { readonly headerKey?: string });\nexport type AndBasicHeaderCallArgs<S extends string> = [string] extends [S] ? [options: CallOptions & { auth: { readonly basicAuth: BasicCredential; readonly headerKey: string } }] : [\"basicAuth\" & S] extends [never] ? [options: CallOptions & { auth: Missing<S> }] : [\"headerKey\" & S] extends [never] ? [options: CallOptions & { auth: Missing<S> }] : [options?: CallOptions];\n"
        );

        // Anonymous alternative present: options always optional.
        let anonymous_included: Vec<AuthAlternative> = vec![
            vec![auth_scheme("bearerAuth", AuthKind::Bearer, &[])],
            vec![],
        ];
        assert_eq!(
            render_call_args(
                &anonymous_included,
                AuthEnforcement::Types,
                "AnonymousIncluded"
            ),
            "export type AnonymousIncludedCallArgs<_S extends string> = [options?: CallOptions];\n"
        );
    }

    #[test]
    fn call_args_mixes_single_and_multi_member_alternatives() {
        // A single-member alternative alongside an AND alternative: the single member's missing
        // record stays the concrete full record inside the `Missing<S>` union, and the chain
        // parenthesizes the second alternative's member checks.
        let mixed: Vec<AuthAlternative> = vec![
            vec![auth_scheme(
                "cookieKey",
                AuthKind::ApiKeyCookie {
                    name: "session".to_owned(),
                },
                &[],
            )],
            vec![
                auth_scheme("basicAuth", AuthKind::Basic, &[]),
                auth_scheme(
                    "queryKey",
                    AuthKind::ApiKeyQuery {
                        name: "api_key".to_owned(),
                    },
                    &[],
                ),
            ],
        ];
        assert_eq!(
            render_call_args(&mixed, AuthEnforcement::Types, "Mixed"),
            "type Missing<S extends string> = { readonly cookieKey: typeof AmbientCookieCredential } | ([\"basicAuth\" & S] extends [never] ? { readonly basicAuth: BasicCredential } : { readonly basicAuth?: BasicCredential }) & ([\"queryKey\" & S] extends [never] ? { readonly queryKey: string } : { readonly queryKey?: string });\nexport type MixedCallArgs<S extends string> = [string] extends [S] ? [options: CallOptions & { auth: { readonly cookieKey: typeof AmbientCookieCredential } | { readonly basicAuth: BasicCredential; readonly queryKey: string } }] : [\"cookieKey\" & S] extends [never] ? ([\"basicAuth\" & S] extends [never] ? [options: CallOptions & { auth: Missing<S> }] : [\"queryKey\" & S] extends [never] ? [options: CallOptions & { auth: Missing<S> }] : [options?: CallOptions]) : [options?: CallOptions];\n"
        );
    }

    #[test]
    fn security_field_covers_every_scheme_kind() {
        let plan: Vec<AuthAlternative> = vec![
            vec![
                auth_scheme("basicAuth", AuthKind::Basic, &[]),
                auth_scheme("bearerAuth", AuthKind::Bearer, &[]),
            ],
            vec![
                auth_scheme(
                    "headerKey",
                    AuthKind::ApiKeyHeader {
                        name: "X-Api-Key".to_owned(),
                    },
                    &[],
                ),
                auth_scheme(
                    "queryKey",
                    AuthKind::ApiKeyQuery {
                        name: "api_key".to_owned(),
                    },
                    &[],
                ),
                auth_scheme(
                    "cookieKey",
                    AuthKind::ApiKeyCookie {
                        name: "session".to_owned(),
                    },
                    &[],
                ),
            ],
            vec![auth_scheme("oauthFlow", AuthKind::OAuth2, &["scope.a"])],
            vec![auth_scheme("oidc", AuthKind::OpenIdConnect, &[])],
            vec![],
        ];
        assert_eq!(
            security_field(&plan),
            "authAlternatives([\n    [{ name: \"basicAuth\", apply: basicCredential, scopes: [] }, { name: \"bearerAuth\", apply: bearerCredential, scopes: [] }],\n    [{ name: \"headerKey\", apply: headerKeyCredential, param: \"X-Api-Key\", scopes: [] }, { name: \"queryKey\", apply: queryKeyCredential, param: \"api_key\", scopes: [] }, { name: \"cookieKey\", apply: cookieKeyCredential, param: \"session\", scopes: [] }],\n    [{ name: \"oauthFlow\", apply: bearerCredential, scopes: [\"scope.a\"] }],\n    [{ name: \"oidc\", apply: bearerCredential, scopes: [] }],\n    [],\n  ])"
        );
    }

    #[test]
    fn basic_and_cookie_schemes_extend_the_runtime_import() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "components": {
                "securitySchemes": {
                    "basicAuth": { "type": "http", "scheme": "basic" },
                    "cookieKey": { "type": "apiKey", "in": "cookie", "name": "session" }
                }
            },
            "paths": {
                "/ping": {
                    "get": {
                        "operationId": "ping",
                        "security": [{ "basicAuth": [], "cookieKey": [] }],
                        "responses": {
                            "200": {
                                "description": "ok",
                                "content": { "application/json": { "schema": { "type": "object" } } }
                            }
                        }
                    }
                }
            }
        });
        let (actual, diagnostics) = emit_operation(document, "ping");
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert!(actual.contains(
            "import { authAlternatives, basicCredential, cookieKeyCredential, execute, executeOrThrow, type AmbientCookieCredential, type BasicCredential, type CallOptions, type OperationDescriptor, type Transport } from"
        ));
    }

    fn emit_auth_module(document: Value) -> (Option<String>, Vec<Diagnostic>) {
        let (_temp, analyzed, config, _source_tuples) =
            analyzed_with_options(&document, false, false);
        let mut sink = DiagnosticSink::new();
        let client = build_client_model(&analyzed, &config, &mut sink);
        let mut registrar = Registrar::new(&mut sink);
        let model = EmissionModel::new(&analyzed, &config, "digest".to_owned(), &mut registrar);
        let files = emit_client_from_model(&model, &mut registrar, &client);
        drop(model);
        let content = files
            .iter()
            .find(|file| file.relative_path == "client/auth.ts")
            .map(|file| file.content.clone());
        (content, sink.into_sorted_vec())
    }

    #[test]
    fn document_auth_providers_renders_scoped_oauth2_and_plain_others() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "components": {
                "securitySchemes": {
                    "oauthScheme": { "type": "oauth2", "flows": { "authorizationCode": {
                        "authorizationUrl": "https://auth.example.test/authorize",
                        "tokenUrl": "https://auth.example.test/token",
                        "scopes": { "scope.a": "A", "scope.b": "B" }
                    } } },
                    "bearerScheme": { "type": "http", "scheme": "bearer" },
                    "keyScheme": { "type": "apiKey", "in": "header", "name": "X-Api-Key" },
                    "oidcScheme": { "type": "openIdConnect", "openIdConnectUrl": "https://idp.example.test/.well-known/openid-configuration" }
                }
            },
            "paths": { "/ping": { "get": {
                "operationId": "ping",
                "security": [
                    { "oauthScheme": ["scope.a"] },
                    { "bearerScheme": [] },
                    { "keyScheme": [] },
                    { "oidcScheme": [] }
                ],
                "responses": { "200": { "description": "ok", "content": { "application/json": { "schema": { "type": "object" } } } } }
            } } }
        });
        let (actual, diagnostics) = emit_auth_module(document);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert_eq!(
            actual.expect("auth module"),
            format!(
                "{HEADER}import type {{ AuthProvider }} from \"../runtime/transport.js\";\n\nexport interface DocumentAuthProviders {{\n  oauthScheme: AuthProvider<\"scope.a\" | \"scope.b\">;\n  bearerScheme: AuthProvider;\n  keyScheme: AuthProvider;\n  oidcScheme: AuthProvider;\n}}\n"
            )
        );
    }

    #[test]
    fn document_auth_provider_includes_undeclared_required_oauth_scope() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "components": {
                "securitySchemes": {
                    "oauthScheme": { "type": "oauth2", "flows": { "authorizationCode": {
                        "authorizationUrl": "https://auth.example.test/authorize",
                        "tokenUrl": "https://auth.example.test/token",
                        "scopes": { "scope.a": "A" }
                    } } }
                }
            },
            "paths": { "/ping": { "get": {
                "operationId": "ping",
                "security": [{ "oauthScheme": ["scope.missing"] }],
                "responses": { "200": { "description": "ok" } }
            } } }
        });
        let (actual, diagnostics) = emit_auth_module(document);
        assert_eq!(diagnostics.len(), 1, "{diagnostics:#?}");
        assert_eq!(diagnostics[0].code, "OASTS5408");
        assert_eq!(diagnostics[0].severity, Severity::Warning);
        assert_eq!(
            actual.expect("auth module"),
            format!(
                "{HEADER}import type {{ AuthProvider }} from \"../runtime/transport.js\";\n\nexport interface DocumentAuthProviders {{\n  oauthScheme: AuthProvider<\"scope.a\" | \"scope.missing\">;\n}}\n"
            )
        );
    }

    #[test]
    fn bearer_format_renders_as_remarks_tsdoc() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "components": {
                "securitySchemes": {
                    "bearerAuth": { "type": "http", "scheme": "bearer", "bearerFormat": "JWT" }
                }
            },
            "paths": { "/ping": { "get": {
                "operationId": "ping",
                "security": [{ "bearerAuth": [] }],
                "responses": { "200": { "description": "ok", "content": { "application/json": { "schema": { "type": "object" } } } } }
            } } }
        });
        let (actual, diagnostics) = emit_auth_module(document);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert_eq!(
            actual.expect("auth module"),
            format!(
                "{HEADER}import type {{ AuthProvider }} from \"../runtime/transport.js\";\n\nexport interface DocumentAuthProviders {{\n  /**\n   * @remarks\n   * Bearer token format: JWT\n   */\n  bearerAuth: AuthProvider;\n}}\n"
            )
        );
    }

    #[test]
    fn a_multi_line_bearer_format_prefixes_every_tsdoc_line() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "components": {
                "securitySchemes": {
                    "bearerAuth": { "type": "http", "scheme": "bearer", "bearerFormat": "JWT\n@deprecated" }
                }
            },
            "paths": { "/ping": { "get": {
                "operationId": "ping",
                "security": [{ "bearerAuth": [] }],
                "responses": { "200": { "description": "ok", "content": { "application/json": { "schema": { "type": "object" } } } } }
            } } }
        });
        let (actual, diagnostics) = emit_auth_module(document);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert_eq!(
            actual.expect("auth module"),
            format!(
                "{HEADER}import type {{ AuthProvider }} from \"../runtime/transport.js\";\n\nexport interface DocumentAuthProviders {{\n  /**\n   * @remarks\n   * Bearer token format: JWT\n   * \\@deprecated\n   */\n  bearerAuth: AuthProvider;\n}}\n"
            )
        );
    }

    #[test]
    fn a_fenced_bearer_format_keeps_its_own_fences() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "components": {
                "securitySchemes": {
                    "bearerAuth": { "type": "http", "scheme": "bearer", "bearerFormat": "```\nX\n```\n@deprecated" }
                }
            },
            "paths": { "/ping": { "get": {
                "operationId": "ping",
                "security": [{ "bearerAuth": [] }],
                "responses": { "200": { "description": "ok", "content": { "application/json": { "schema": { "type": "object" } } } } }
            } } }
        });
        let (actual, diagnostics) = emit_auth_module(document);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert_eq!(
            actual.expect("auth module"),
            format!(
                "{HEADER}import type {{ AuthProvider }} from \"../runtime/transport.js\";\n\nexport interface DocumentAuthProviders {{\n  /**\n   * @remarks\n   * Bearer token format: ```\n   * X\n   * ```\n   * \\@deprecated\n   */\n  bearerAuth: AuthProvider;\n}}\n"
            )
        );
    }

    #[test]
    fn empty_declared_scopes_renders_plain_provider() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "components": {
                "securitySchemes": {
                    "oauthScheme": { "type": "oauth2", "flows": { "authorizationCode": {
                        "authorizationUrl": "https://auth.example.test/authorize",
                        "tokenUrl": "https://auth.example.test/token",
                        "scopes": {}
                    } } }
                }
            },
            "paths": { "/ping": { "get": {
                "operationId": "ping",
                "security": [{ "oauthScheme": [] }],
                "responses": { "200": { "description": "ok", "content": { "application/json": { "schema": { "type": "object" } } } } }
            } } }
        });
        let (actual, diagnostics) = emit_auth_module(document);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert_eq!(
            actual.expect("auth module"),
            format!(
                "{HEADER}import type {{ AuthProvider }} from \"../runtime/transport.js\";\n\nexport interface DocumentAuthProviders {{\n  oauthScheme: AuthProvider;\n}}\n"
            )
        );
    }

    #[test]
    fn schemeless_document_emits_no_auth_module() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "paths": { "/ping": { "get": {
                "operationId": "ping",
                "responses": { "200": { "description": "ok", "content": { "application/json": { "schema": { "type": "object" } } } } }
            } } }
        });
        let (actual, diagnostics) = emit_auth_module(document);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert!(
            actual.is_none(),
            "expected no client/auth.ts, got {actual:?}"
        );
    }

    #[test]
    fn auth_module_deterministic_order() {
        // Declared in components as zulu, alpha, mike; referenced by the operation in a different
        // order (mike, zulu, alpha). The module must follow scheme-declaration order, not
        // reference order and not alphabetical order.
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "components": {
                "securitySchemes": {
                    "zulu": { "type": "http", "scheme": "bearer" },
                    "alpha": { "type": "apiKey", "in": "header", "name": "X-Alpha" },
                    "mike": { "type": "apiKey", "in": "header", "name": "X-Mike" }
                }
            },
            "paths": { "/ping": { "get": {
                "operationId": "ping",
                "security": [{ "mike": [] }, { "zulu": [] }, { "alpha": [] }],
                "responses": { "200": { "description": "ok", "content": { "application/json": { "schema": { "type": "object" } } } } }
            } } }
        });
        let (actual, diagnostics) = emit_auth_module(document);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert_eq!(
            actual.expect("auth module"),
            format!(
                "{HEADER}import type {{ AuthProvider }} from \"../runtime/transport.js\";\n\nexport interface DocumentAuthProviders {{\n  zulu: AuthProvider;\n  alpha: AuthProvider;\n  mike: AuthProvider;\n}}\n"
            )
        );
    }

    #[test]
    fn call_args_quotes_non_identifier_scheme_names() {
        // Security scheme names are arbitrary component-map keys: a kebab-case name must emit a
        // quoted property key and a correctly escaped string-literal type, in both the concrete
        // and the per-member conditional record shapes.
        let kebab: Vec<AuthAlternative> = vec![vec![auth_scheme("api-key", AuthKind::Bearer, &[])]];
        assert_eq!(
            render_call_args(&kebab, AuthEnforcement::Types, "Kebab"),
            "type Req = [options: CallOptions & { auth: { readonly \"api-key\": string } }];\nexport type KebabCallArgs<S extends string> = [string] extends [S] ? Req : [\"api-key\" & S] extends [never] ? Req : [options?: CallOptions];\n"
        );

        let mixed_and: Vec<AuthAlternative> = vec![vec![
            auth_scheme("api-key", AuthKind::Bearer, &[]),
            auth_scheme("plain", AuthKind::Basic, &[]),
        ]];
        assert_eq!(
            render_call_args(&mixed_and, AuthEnforcement::Types, "KebabAnd"),
            "type Missing<S extends string> = ([\"api-key\" & S] extends [never] ? { readonly \"api-key\": string } : { readonly \"api-key\"?: string }) & ([\"plain\" & S] extends [never] ? { readonly plain: BasicCredential } : { readonly plain?: BasicCredential });\nexport type KebabAndCallArgs<S extends string> = [string] extends [S] ? [options: CallOptions & { auth: { readonly \"api-key\": string; readonly plain: BasicCredential } }] : [\"api-key\" & S] extends [never] ? [options: CallOptions & { auth: Missing<S> }] : [\"plain\" & S] extends [never] ? [options: CallOptions & { auth: Missing<S> }] : [options?: CallOptions];\n"
        );
    }

    #[test]
    fn call_args_alias_runtime_mode_is_unconditional() {
        let secured: Vec<AuthAlternative> =
            vec![vec![auth_scheme("bearerAuth", AuthKind::Bearer, &[])]];
        assert_eq!(
            render_call_args(&secured, AuthEnforcement::Runtime, "InheritedRootOnly"),
            "export type InheritedRootOnlyCallArgs<_S extends string> = [options?: CallOptions];\n"
        );
    }

    #[test]
    fn generic_wrapper_signature_threads_transport_and_call_args() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "paths": {
                "/ping": {
                    "get": {
                        "operationId": "ping",
                        "responses": {
                            "200": {
                                "description": "ok",
                                "content": { "application/json": { "schema": { "type": "object" } } }
                            }
                        }
                    }
                }
            }
        });
        let (actual, diagnostics) = emit_operation(document, "ping");
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert!(actual.contains(
            "export async function ping<S extends string = never>(transport: Transport<S>, input: PingInput, ...args: PingCallArgs<S>): Promise<PingResult> {\n  return execute<PingResult>(transport, descriptor, input, args[0]);\n}"
        ));
        assert!(actual.contains(
            "export async function pingOrThrow<S extends string = never>(transport: Transport<S>, input: PingInput, ...args: PingCallArgs<S>): Promise<"
        ));
        assert!(
            actual
                .contains("export type PingCallArgs<_S extends string> = [options?: CallOptions];")
        );
    }

    /// Two bindings an operation module emitted unconditionally and did not always read. Both are
    /// errors in a consumer compiling generated code with `noUnusedLocals`/`noUnusedParameters`,
    /// which is a bar this repo's own `--strict` gate does not reach.
    #[test]
    fn unread_kernel_import_and_scheme_parameter_are_not_emitted() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "security": [{ "bearerAuth": [] }],
            "paths": {
                "/open": {
                    "get": {
                        "operationId": "readOpen",
                        "security": [],
                        "responses": {
                            "200": {
                                "description": "ok",
                                "content": { "application/json": { "schema": { "type": "object" } } }
                            }
                        }
                    }
                },
                "/secured": {
                    "get": {
                        "operationId": "readSecured",
                        "responses": {
                            "200": {
                                "description": "ok",
                                "content": { "application/json": { "schema": { "type": "object" } } }
                            }
                        }
                    }
                }
            },
            "components": {
                "securitySchemes": { "bearerAuth": { "type": "http", "scheme": "bearer" } }
            }
        });

        // Nothing bound: the orThrow variant really does call the runtime entry point.
        let (unbound, diagnostics) = emit_operation(document.clone(), "readopen");
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert!(unbound.contains("executeOrThrow"));
        // No auth-conditional tuple, so the scheme parameter is declared and never read.
        assert!(
            unbound.contains(
                "export type ReadOpenCallArgs<_S extends string> = [options?: CallOptions];"
            ),
            "{unbound}"
        );

        // Response validation bound: orThrow goes through `unwrap` over the base function instead,
        // so the runtime entry point is never named and must not be imported.
        let bound = emit_validated_operation(document.clone(), "readopen", false, true);
        assert!(!bound.contains("executeOrThrow"), "{bound}");
        assert!(bound.contains("import { unwrap } from"), "{bound}");

        // The secured operation is the contrast: its tuple reads the parameter, so it keeps the
        // plain name and every reference to it still resolves.
        let (secured, diagnostics) = emit_operation(document, "readsecured");
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert!(
            secured.contains(
                "export type ReadSecuredCallArgs<S extends string> = [string] extends [S] ?"
            ),
            "{secured}"
        );
        assert!(!secured.contains("ReadSecuredCallArgs<_S"), "{secured}");
    }

    // --- generated validation binding ----------------------------------------------------------

    /// Emits every client file with the validators artifact enabled and the generated engine bound
    /// to the given request/response directions, returning the files and sorted diagnostics. Errors
    /// are not asserted away, so callers can cover diagnosed-but-still-emitted shapes.
    fn emit_validated_files(
        document: &Value,
        request: bool,
        response: bool,
    ) -> (Vec<GeneratedFile>, Vec<Diagnostic>) {
        emit_validation_files(document, request, response, "generated")
    }

    fn emit_validation_files(
        document: &Value,
        request: bool,
        response: bool,
        engine: &str,
    ) -> (Vec<GeneratedFile>, Vec<Diagnostic>) {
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
                "validators": engine == "generated",
                "zod": engine == "zod"
            },
            "client": {
                "authEnforcement": "types",
                "baseUrl": { "source": "literal", "value": "https://api.example.test/v1" }
            },
            "validation": {
                "engine": engine,
                "request": request,
                "response": response,
                "unchecked": "allow"
            }
        });
        let config = load_single_from_json(
            &temp.path().join("oasts.json"),
            &serde_json::to_vec(&config).expect("config JSON"),
        )
        .expect("resolved config");
        let mut sink = DiagnosticSink::new();
        let graph = load_graph(&config, &mut InputRecorder::off(), &mut sink).expect("graph");
        let source_tuples = graph.source_tuples();
        let ir = parse(&graph, &mut sink).expect("IR");
        let analyzed = analyze(ir, &config, &mut sink);
        let client = build_client_model(&analyzed, &config, &mut sink);
        let files = emit_artifacts(
            &analyzed,
            &config,
            &source_tuples,
            Some(&client),
            &mut InputRecorder::off(),
            &mut sink,
        );
        (files, sink.into_sorted_vec())
    }

    /// Emits one client operation file with generated validation bound, asserting a clean compile.
    fn emit_validated_operation(
        document: Value,
        suffix: &str,
        request: bool,
        response: bool,
    ) -> String {
        let (files, diagnostics) = emit_validated_files(&document, request, response);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        operation_file(&files, suffix)
    }

    fn operation_file(files: &[GeneratedFile], suffix: &str) -> String {
        files
            .iter()
            .find(|file| file.relative_path == format!("client/operations/{suffix}.ts"))
            .expect("operation file")
            .content
            .clone()
    }

    fn generated_file(files: &[GeneratedFile], relative_path: &str) -> String {
        files
            .iter()
            .find(|file| file.relative_path == relative_path)
            .expect("generated file")
            .content
            .clone()
    }

    fn parameter_operation_document() -> Value {
        json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/things/{id}": {
                    "get": {
                        "operationId": "readthing",
                        "parameters": [
                            { "name": "id", "in": "path", "required": true, "schema": { "type": "string" } },
                            { "name": "limit", "in": "query", "required": false, "schema": { "type": "integer", "minimum": 1 } },
                            { "name": "X-Tag", "in": "header", "required": false, "schema": { "type": "string" } }
                        ],
                        "responses": {
                            "200": {
                                "description": "ok",
                                "content": { "application/json": { "schema": { "type": "object", "properties": { "value": { "type": "string" } } } } }
                            }
                        }
                    }
                }
            }
        })
    }

    fn body_and_branches_document(body_required: bool) -> Value {
        json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/make": {
                    "post": {
                        "operationId": "makething",
                        "requestBody": {
                            "required": body_required,
                            "content": { "application/json": { "schema": { "type": "object", "required": ["name"], "properties": { "name": { "type": "string" } } } } }
                        },
                        "responses": {
                            "200": { "description": "ok", "content": { "application/json": { "schema": { "type": "object", "properties": { "id": { "type": "string" } } } } } },
                            "4XX": { "description": "client error", "content": { "application/json": { "schema": { "type": "object", "properties": { "code": { "type": "integer" } } } } } },
                            "default": { "description": "unexpected", "content": { "application/json": { "schema": { "type": "object", "properties": { "code": { "type": "integer" } } } } } }
                        }
                    }
                }
            }
        })
    }

    fn optional_body_bodyless_document() -> Value {
        json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/save": {
                    "put": {
                        "operationId": "savething",
                        "requestBody": {
                            "required": false,
                            "content": { "application/json": { "schema": { "type": "object", "properties": { "name": { "type": "string" } } } } }
                        },
                        "responses": { "204": { "description": "saved" } }
                    }
                }
            }
        })
    }

    #[test]
    fn engine_off_leaves_the_operation_bytes_unwrapped() {
        // With the engine off the client is byte-identical to today: no validator imports, no issue
        // buffers, and both functions delegate straight to the runtime.
        let (content, diagnostics) = emit_operation(parameter_operation_document(), "readthing");
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert!(content.contains(
            "export async function readthing<S extends string = never>(transport: Transport<S>, input: ReadthingInput, ...args: ReadthingCallArgs<S>): Promise<ReadthingResult> {\n  return execute<ReadthingResult>(transport, descriptor, input, args[0]);\n}"
        ));
        assert!(content.contains(
            "export async function readthingOrThrow<S extends string = never>(transport: Transport<S>, input: ReadthingInput, ...args: ReadthingCallArgs<S>): Promise<{ data: ReadthingResponse200; meta: ResponseMeta }> {\n  return executeOrThrow<ReadthingResult>(transport, descriptor, input, args[0]);\n}"
        ));
        assert!(!content.contains("Issue"));
        assert!(!content.contains("validators/"));
        assert!(!content.contains("requestIssues"));
        assert!(!content.contains("unwrap"));
    }

    fn positional_validation_document() -> Value {
        let accepted = json!({ "204": { "description": "accepted" } });
        json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/document": { "post": {
                    "operationId": "uploaddocument",
                    "requestBody": { "required": true, "content": { "multipart/mixed": {
                        "schema": { "type": "array", "prefixItems": [{ "type": "object", "required": ["id"], "properties": { "id": { "type": "integer" } } }, {}, { "type": "integer" }] },
                        "prefixEncoding": [{ "contentType": "application/json" }, { "contentType": "image/png" }, { "contentType": "text/plain", "headers": { "X-Seq": { "schema": { "type": "string" } } } }]
                    } } },
                    "responses": accepted.clone()
                } },
                "/page": { "post": {
                    "operationId": "publishpage",
                    "requestBody": { "required": false, "content": { "multipart/related": {
                        "schema": { "type": "array", "prefixItems": [{ "type": "string" }], "items": { "type": "string", "minLength": 1 } },
                        "prefixEncoding": [{ "contentType": "text/html" }, { "contentType": "text/css", "headers": { "X-Seq": { "schema": { "type": "string" } } } }],
                        "itemEncoding": { "contentType": "text/css,text/plain" }
                    } } },
                    "responses": accepted.clone()
                } },
                "/form": { "post": {
                    "operationId": "submitform",
                    "requestBody": { "required": true, "content": { "multipart/form-data": {
                        "schema": { "type": "array",
                            "prefixItems": [{ "type": "object", "properties": { "x-meta": { "type": "string" } } }, { "type": "object", "properties": { "file": {} } }],
                            "items": { "type": "object", "properties": { "note": { "type": "string", "maxLength": 3 } } } },
                        "prefixEncoding": [{}, { "contentType": "image/png" }]
                    } } },
                    "responses": accepted.clone()
                } },
                "/optional-form": { "post": {
                    "operationId": "optionalform",
                    "requestBody": { "required": false, "content": { "multipart/form-data": {
                        "schema": { "type": "array", "prefixItems": [{ "type": "object", "properties": { "x-a": { "type": "string" } } }] }
                    } } },
                    "responses": accepted.clone()
                } },
                "/anything": { "post": {
                    "operationId": "submitanything",
                    "requestBody": { "required": true, "content": { "multipart/form-data": {
                        "schema": { "type": "array", "items": { "type": "object", "maxProperties": 1, "additionalProperties": { "type": "string", "minLength": 1 } } }
                    } } },
                    "responses": accepted.clone()
                } },
                "/bundle": { "post": {
                    "operationId": "sendbundle",
                    "requestBody": { "required": true, "content": { "multipart/mixed": {
                        "schema": { "type": "array", "items": { "type": "array", "prefixItems": [{ "type": "string" }] } },
                        "itemEncoding": { "contentType": "multipart/mixed", "prefixEncoding": [{}] }
                    } } },
                    "responses": accepted
                } }
            }
        })
    }

    #[test]
    fn a_body_ordered_by_position_is_validated_slot_by_slot() {
        // A binary slot, a nested slot and a caller-named slot carry nothing their schema describes, so they get no check; a wrapper is read through its `body`, a named part through its key, and every element past the prefix with its own index.
        // Every read through an element is optional-chained, so a hole or `null` element reaches the validator as `undefined` instead of throwing.
        for (engine, directory) in [("generated", "validators"), ("zod", "zod")] {
            let (files, diagnostics) =
                emit_validation_files(&positional_validation_document(), true, false, engine);
            assert!(diagnostics.is_empty(), "{diagnostics:#?}");
            let checks = |suffix: &str| {
                let content = operation_file(&files, suffix);
                let start = content
                    .find("  const requestIssues: Issue[] = [];\n")
                    .map(|start| start + "  const requestIssues: Issue[] = [];\n".len());
                let end = content.find("  if (requestIssues.length > 0) {");
                start
                    .zip(end)
                    .map(|(start, end)| content[start..end].to_owned())
            };
            assert_eq!(
                checks("uploaddocument").as_deref(),
                Some(concat!(
                    "  if (input.body != null) {\n",
                    "    validateUploaddocumentRequestBodyItem0(input.body[0], [\"body\", 0], requestIssues);\n",
                    "    validateUploaddocumentRequestBodyItem2(input.body[2]?.body, [\"body\", 2, \"body\"], requestIssues);\n",
                    "  }\n",
                )),
                "{engine}"
            );
            assert_eq!(
                checks("publishpage").as_deref(),
                Some(concat!(
                    "  if (input.body?.[0] !== undefined) {\n",
                    "    validatePublishpageRequestBodyItem0(input.body?.[0], [\"body\", 0], requestIssues);\n",
                    "  }\n",
                    "  if (input.body?.[1]?.body !== undefined) {\n",
                    "    validatePublishpageRequestBodyItem1(input.body?.[1]?.body, [\"body\", 1, \"body\"], requestIssues);\n",
                    "  }\n",
                    "  const [, , ...bodyItems] = (input.body ?? []);\n",
                    "  for (const [index, item] of bodyItems.entries()) {\n",
                    "    validatePublishpageRequestBodyItems(item?.body, [\"body\", 2 + index, \"body\"], requestIssues);\n",
                    "  }\n",
                )),
                "{engine}"
            );
            assert_eq!(
                checks("submitform").as_deref(),
                Some(concat!(
                    "  if (input.body != null) {\n",
                    "    validateSubmitformRequestBodyItem0(input.body[0]?.[\"x-meta\"], [\"body\", 0, \"x-meta\"], requestIssues);\n",
                    "    const [, , ...bodyItems] = input.body;\n",
                    "    for (const [index, item] of bodyItems.entries()) {\n",
                    "      validateSubmitformRequestBodyItems(item?.note, [\"body\", 2 + index, \"note\"], requestIssues);\n",
                    "    }\n",
                    "  }\n",
                )),
                "{engine}"
            );
            assert_eq!(
                checks("optionalform").as_deref(),
                Some(concat!(
                    "  if (input.body?.[0]?.[\"x-a\"] !== undefined) {\n",
                    "    validateOptionalformRequestBodyItem0(input.body?.[0]?.[\"x-a\"], [\"body\", 0, \"x-a\"], requestIssues);\n",
                    "  }\n",
                )),
                "{engine}"
            );
            assert_eq!(checks("submitanything"), None, "{engine}");
            assert_eq!(checks("sendbundle"), None, "{engine}");
            let declarations =
                generated_file(&files, &format!("{directory}/operations/submitform.ts"));
            for name in [
                "validateSubmitformRequestBodyItem0",
                "validateSubmitformRequestBodyItems",
            ] {
                assert!(
                    declarations.contains(&format!("export function {name}(")),
                    "{engine} {name}\n{declarations}"
                );
            }
            assert!(
                !declarations.contains("validateSubmitformRequestBodyItem1"),
                "{engine}\n{declarations}"
            );
        }
    }

    #[test]
    fn a_positional_body_that_can_carry_uploads_counts_its_parts_without_comparing_them() {
        // An upload is binary data no schema keyword evaluates, so `uniqueItems` and `contains` are left out wherever a part can be one: a byte part, the byte arm of a mixed part, or a nested part; `maxItems` still counts the parts.
        for (encoding, rest) in [
            (json!({ "contentType": "image/png" }), json!({})),
            (json!({ "contentType": "text/plain, image/png" }), json!({})),
            (
                json!({ "contentType": "multipart/mixed", "prefixEncoding": [{ "contentType": "text/plain" }] }),
                json!({ "type": "array", "prefixItems": [{ "type": "string" }] }),
            ),
        ] {
            let document = positional_document(
                json!({ "multipart/mixed": {
                    "schema": { "type": "array", "items": rest, "maxItems": 2, "uniqueItems": true, "contains": { "type": "string" } },
                    "itemEncoding": encoding
                } }),
                json!({}),
            );
            let (files, _) = emit_validation_files(&document, true, false, "generated");
            let declarations = generated_file(&files, "validators/operations/upload.ts");
            assert!(
                declarations.contains(
                    "export function validateUploadRequestBodyParts(value: unknown, path: readonly (string | number)[], issues: Issue[], _evaluatedProperty?: (key: string) => void, _evaluatedItem?: (index: number) => void): void {\n  if (isArray(value)) {\n    if (value.length > 2) {\n      issues.push(issue(path, \"more items than maxItems 2\"));\n    }\n  } else {\n"
                ),
                "{encoding}\n{declarations}"
            );
        }
        // Without `maxItems` nothing is left to check over the parts.
        let document = positional_document(
            json!({ "multipart/mixed": {
                "schema": { "type": "array", "items": {}, "uniqueItems": true },
                "itemEncoding": { "contentType": "image/png" }
            } }),
            json!({}),
        );
        let content = emit_validated_operation(document, "upload", true, false);
        assert!(!content.contains("positionalPartValues"), "{content}");
    }

    #[test]
    fn a_positional_body_admitting_no_part_keeps_its_empty_tuple() {
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/none": { "post": {
                    "operationId": "sendNone",
                    "requestBody": { "required": true, "content": { "multipart/mixed": {
                        "schema": { "type": "array", "prefixItems": [], "items": false }
                    } } },
                    "responses": { "204": { "description": "accepted" } }
                } },
                "/one": { "post": {
                    "operationId": "sendOne",
                    "requestBody": { "required": true, "content": { "multipart/mixed": {
                        "schema": { "type": "array", "prefixItems": [{ "type": "string" }] },
                        "prefixEncoding": [{ "contentType": "text/plain" }]
                    } } },
                    "responses": { "204": { "description": "accepted" } }
                } }
            }
        });
        let (files, diagnostics) = emit_all_client_files(&document);
        assert_eq!(
            diagnostics
                .iter()
                .map(|diagnostic| (diagnostic.code, diagnostic.severity))
                .collect::<Vec<_>>(),
            [("OASTS5119", Severity::Warning)]
        );
        let none = operation_file(&files, "sendnone");
        assert!(none.contains("  body: [];\n"), "{none}");
        let one = operation_file(&files, "sendone");
        assert!(one.contains("  body: [string];\n"), "{one}");
    }

    #[test]
    fn a_positional_body_declares_one_check_over_its_parts() {
        let document = positional_document(
            json!({ "multipart/mixed": {
                "schema": { "type": "array", "items": { "type": "string" }, "minItems": 3, "maxItems": 3, "uniqueItems": true },
                "itemEncoding": { "contentType": "text/plain" }
            } }),
            json!({}),
        );
        // The whole-body check carries only the array keywords: each part's own schema is checked slot by slot.
        for (engine, directory, expected) in [
            (
                "generated",
                "validators",
                "  if (isArray(value)) {\n    if (value.length < 3) {\n      issues.push(issue(path, \"fewer items than minItems 3\"));\n    }\n    if (value.length > 3) {\n      issues.push(issue(path, \"more items than maxItems 3\"));\n    }\n    let unique0 = true;\n",
            ),
            (
                "zod",
                "zod",
                "export const uploadRequestBodyPartsSchema = z.array(z.unknown()).check(z.minLength(3)).check(z.maxLength(3)).check(uniqueItems());\n",
            ),
        ] {
            let (files, diagnostics) = emit_validation_files(&document, true, false, engine);
            assert!(diagnostics.is_empty(), "{diagnostics:#?}");
            let declarations = generated_file(&files, &format!("{directory}/operations/upload.ts"));
            assert!(
                declarations.contains("export function validateUploadRequestBodyParts("),
                "{engine}\n{declarations}"
            );
            assert!(declarations.contains(expected), "{engine}\n{declarations}");
        }
    }

    #[test]
    fn request_validation_guards_parameters_across_locations_and_omits_the_response_block() {
        let content =
            emit_validated_operation(parameter_operation_document(), "readthing", true, false);
        assert!(content.contains(
            r#"export async function readthing<S extends string = never>(transport: Transport<S>, input: ReadthingInput, ...args: ReadthingCallArgs<S>): Promise<ReadthingResult> {
  const requestIssues: Issue[] = [];
  if (input.path?.id !== undefined) {
    validateReadthingPathId(input.path?.id, ["path", "id"], requestIssues);
  }
  if (input.query?.limit !== undefined) {
    validateReadthingQueryLimit(input.query?.limit, ["query", "limit"], requestIssues);
  }
  if (input.header?.["X-Tag"] !== undefined) {
    validateReadthingHeaderXTag(input.header?.["X-Tag"], ["header", "X-Tag"], requestIssues);
  }
  if (requestIssues.length > 0) {
    return { outcome: "request-validation", ok: false, issues: requestIssues };
  }
  return execute<ReadthingResult>(transport, descriptor, input, args[0]);
}"#
        ), "base function mismatch:\n{content}");
        // Response validation is off: no post-dispatch block, and the response validator stays unimported.
        assert!(!content.contains("const result = await execute"));
        assert!(!content.contains("validateReadthingResponse200"));
        assert!(content.contains("import type { Issue } from \"../../validators/runtime.js\";"));
        assert!(content.contains("import { unwrap } from \"../../runtime/result.js\";"));
        assert!(content.contains(
            "import { validateReadthingHeaderXTag, validateReadthingPathId, validateReadthingQueryLimit } from \"../../validators/operations/readthing.js\";"
        ));
        assert!(content.contains(
            "export async function readthingOrThrow<S extends string = never>(transport: Transport<S>, input: ReadthingInput, ...args: ReadthingCallArgs<S>): Promise<{ data: ReadthingResponse200; meta: ResponseMeta }> {\n  return unwrap(await readthing(transport, input, ...args));\n}"
        ));
    }

    #[test]
    fn response_validation_wraps_the_documented_branch_and_omits_the_request_block() {
        let content =
            emit_validated_operation(parameter_operation_document(), "readthing", false, true);
        assert!(content.contains(
            r#"export async function readthing<S extends string = never>(transport: Transport<S>, input: ReadthingInput, ...args: ReadthingCallArgs<S>): Promise<ReadthingResult> {
  const result = await execute<ReadthingResult>(transport, descriptor, input, args[0]);
  if (result.outcome === 200) {
    const responseIssues: Issue[] = [];
    validateReadthingResponse200(result.data, [], responseIssues);
    if (responseIssues.length > 0) {
      return { outcome: "response-validation", ok: false, match: result.outcome, status: result.status, issues: responseIssues, meta: result.meta };
    }
  }
  return result;
}"#
        ), "base function mismatch:\n{content}");
        // Request validation is off: no pre-dispatch block, and no parameter validators are imported.
        assert!(!content.contains("requestIssues"));
        assert!(!content.contains("validateReadthingPathId"));
        assert!(content.contains(
            "import { validateReadthingResponse200 } from \"../../validators/operations/readthing.js\";"
        ));
    }

    #[test]
    fn request_and_response_validation_wrap_parameters_and_the_response_together() {
        let content =
            emit_validated_operation(parameter_operation_document(), "readthing", true, true);
        assert!(
            content.contains(
                r#"  const requestIssues: Issue[] = [];
  if (input.path?.id !== undefined) {
    validateReadthingPathId(input.path?.id, ["path", "id"], requestIssues);
  }"#
            ),
            "request block mismatch:\n{content}"
        );
        assert!(content.contains(
            r#"  const result = await execute<ReadthingResult>(transport, descriptor, input, args[0]);
  if (result.outcome === 200) {
    const responseIssues: Issue[] = [];
    validateReadthingResponse200(result.data, [], responseIssues);"#
        ), "response block mismatch:\n{content}");
        assert!(content.contains(
            "import { validateReadthingHeaderXTag, validateReadthingPathId, validateReadthingQueryLimit, validateReadthingResponse200 } from \"../../validators/operations/readthing.js\";"
        ));
    }

    #[test]
    fn request_and_response_validation_wrap_a_required_body_and_a_default_branch() {
        let content =
            emit_validated_operation(body_and_branches_document(true), "makething", true, true);
        // A required body is validated unconditionally; the default branch selects data vs error on ok.
        assert!(content.contains(
            r#"export async function makething<S extends string = never>(transport: Transport<S>, input: MakethingInput, ...args: MakethingCallArgs<S>): Promise<MakethingResult> {
  const requestIssues: Issue[] = [];
  validateMakethingRequestBody(input.body, ["body"], requestIssues);
  if (requestIssues.length > 0) {
    return { outcome: "request-validation", ok: false, issues: requestIssues };
  }
  const result = await execute<MakethingResult>(transport, descriptor, input, args[0]);
  if (result.outcome === 200 || result.outcome === "4XX" || result.outcome === "default") {
    const responseIssues: Issue[] = [];
    if (result.outcome === 200) {
      validateMakethingResponse200(result.data, [], responseIssues);
    } else if (result.outcome === "4XX") {
      validateMakethingResponse4XX(result.error, [], responseIssues);
    } else if (result.outcome === "default") {
      if (result.ok) {
        validateMakethingResponseDefault(result.data, [], responseIssues);
      } else {
        validateMakethingResponseDefault(result.error, [], responseIssues);
      }
    }
    if (responseIssues.length > 0) {
      return { outcome: "response-validation", ok: false, match: result.outcome, status: result.status, issues: responseIssues, meta: result.meta };
    }
  }
  return result;
}"#
        ), "base function mismatch:\n{content}");
        assert!(content.contains(
            "export async function makethingOrThrow<S extends string = never>(transport: Transport<S>, input: MakethingInput, ...args: MakethingCallArgs<S>): Promise<{ data: MakethingResponse200; meta: ResponseMeta } | { data: MakethingResponseDefault; meta: ResponseMeta }> {\n  return unwrap(await makething(transport, input, ...args));\n}"
        ));
    }

    #[test]
    fn an_optional_body_is_presence_guarded_and_a_bodyless_response_is_skipped() {
        let content =
            emit_validated_operation(optional_body_bodyless_document(), "savething", true, true);
        // Optional body → presence guard; the 204 branch carries no JSON body, so response validation
        // adds nothing and the function returns the raw execute result.
        assert!(content.contains(
            r#"export async function savething<S extends string = never>(transport: Transport<S>, input: SavethingInput, ...args: SavethingCallArgs<S>): Promise<SavethingResult> {
  const requestIssues: Issue[] = [];
  if (input.body !== undefined) {
    validateSavethingRequestBody(input.body, ["body"], requestIssues);
  }
  if (requestIssues.length > 0) {
    return { outcome: "request-validation", ok: false, issues: requestIssues };
  }
  return execute<SavethingResult>(transport, descriptor, input, args[0]);
}"#
        ), "base function mismatch:\n{content}");
        assert!(!content.contains("const result = await execute"));
        assert!(content.contains(
            "import { validateSavethingRequestBody } from \"../../validators/operations/savething.js\";"
        ));
    }

    // --- non-JSON request bodies ---------------------------------------------------------------

    /// A form-urlencoded body with a required and an optional field, a multipart body mixing a
    /// value field, a binary upload and a wrapped field, and a content-type-discriminated body with
    /// one JSON arm and one text arm. One document so the cross-artifact check covers every shape.
    fn non_json_bodies_document() -> Value {
        json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/form": {
                    "post": {
                        "operationId": "sendform",
                        "requestBody": {
                            "required": true,
                            "content": { "application/x-www-form-urlencoded": { "schema": {
                                "type": "object",
                                "required": ["name"],
                                "properties": {
                                    "name": { "type": "string", "minLength": 1 },
                                    "tag list": { "type": "array", "items": { "type": "string" } },
                                    "tag-list": { "type": "array", "items": { "type": "string" } },
                                    "***": { "type": "string" }
                                }
                            } } }
                        },
                        "responses": { "204": { "description": "ok" } }
                    }
                },
                "/upload": {
                    "post": {
                        "operationId": "sendupload",
                        "requestBody": {
                            "required": false,
                            "content": { "multipart/form-data": {
                                "schema": {
                                    "type": "object",
                                    "required": ["meta"],
                                    "properties": {
                                        "meta": { "type": "object", "properties": { "label": { "type": "string" } } },
                                        "file": { "type": "string", "format": "binary" },
                                        "note": { "type": "object", "properties": { "text": { "type": "string" } } },
                                        "extra note": { "type": "string" }
                                    }
                                },
                                "encoding": {
                                    "meta": { "contentType": "application/json" },
                                    "note": { "contentType": "application/json, application/xml" }
                                }
                            } }
                        },
                        "responses": { "204": { "description": "ok" } }
                    }
                },
                "/either": {
                    "post": {
                        "operationId": "sendeither",
                        "requestBody": {
                            "required": true,
                            "content": {
                                "application/json": { "schema": { "type": "object", "properties": { "a": { "type": "string" } } } },
                                "text/plain": { "schema": { "type": "string" } }
                            }
                        },
                        "responses": { "204": { "description": "ok" } }
                    }
                },
                "/blob": {
                    "post": {
                        "operationId": "sendblob",
                        "requestBody": {
                            "required": true,
                            "content": { "application/octet-stream": { "schema": { "type": "string", "format": "binary" } } }
                        },
                        "responses": { "204": { "description": "ok" } }
                    }
                },
                "/empty": {
                    "post": {
                        "operationId": "sendempty",
                        "requestBody": { "required": true, "content": {} },
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        })
    }

    #[test]
    fn a_body_with_no_schema_value_carries_no_validator() {
        // A binary body is a `Blob`, and an empty content map plans nothing at all; neither carries
        // a schema a validator could check, so neither emits a check or a declaration.
        let (files, diagnostics) = emit_validated_files(&non_json_bodies_document(), true, false);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        for operation in ["sendblob", "sendempty"] {
            let content = operation_file(&files, operation);
            assert!(
                !content.contains("requestIssues"),
                "{operation}:\n{content}"
            );
        }
    }

    #[test]
    fn form_fields_are_validated_individually_and_guarded_by_requiredness() {
        let content = emit_validated_operation(non_json_bodies_document(), "sendform", true, false);
        // One validator per field, reached through the body rather than applied to it. The required
        // field is always sent, so it is unguarded; the optional one is presence-guarded, and its
        // non-identifier key is bracket-accessed exactly as a parameter's would be.
        assert!(
            content.contains(
                r#"  const requestIssues: Issue[] = [];
  if (input.body != null) {
    validateSendformRequestBodyName(input.body.name, ["body", "name"], requestIssues);
    if (input.body["tag list"] !== undefined) {
      validateSendformRequestBodyTagList(input.body["tag list"], ["body", "tag list"], requestIssues);
    }
"#
            ),
            "form field checks mismatch:\n{content}"
        );
        // The body itself carries no validator: a form body has no schema of its own to check.
        assert!(
            !content.contains("validateSendformRequestBody("),
            "{content}"
        );
        // `tag list` and `tag-list` collapse onto one identifier under Pascal normalization, so the
        // later field takes a bumped suffix and each name still describes its own field. A key with
        // no identifier content at all falls back to its position instead.
        assert!(
            content.contains(
                r#"    if (input.body["tag-list"] !== undefined) {
      validateSendformRequestBodyTagList2(input.body["tag-list"], ["body", "tag-list"], requestIssues);
    }
    if (input.body["***"] !== undefined) {
      validateSendformRequestBodyField3(input.body["***"], ["body", "***"], requestIssues);
    }
  }"#
            ),
            "collision and fallback naming mismatch:\n{content}"
        );
    }

    #[test]
    fn a_multipart_binary_upload_carries_no_validator_and_an_optional_body_chains() {
        let (files, diagnostics) = emit_validated_files(&non_json_bodies_document(), true, false);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let content = operation_file(&files, "sendupload");
        // The body is optional, so every field access optional-chains through it — which is why the
        // required `meta` field is still guarded. A wrapped field renders `{ body, contentType }`,
        // so its validator applies to the payload and its issue path names that hop.
        assert!(
            content.contains(
                r#"  const requestIssues: Issue[] = [];
  if (input.body?.meta !== undefined) {
    validateSenduploadRequestBodyMeta(input.body?.meta, ["body", "meta"], requestIssues);
  }
  if (input.body?.note?.body !== undefined) {
    validateSenduploadRequestBodyNote(input.body?.note?.body, ["body", "note", "body"], requestIssues);
  }
"#
            ),
            "multipart checks mismatch:\n{content}"
        );
        // `file` renders `Blob | File`, which carries no schema value — neither called nor declared.
        assert!(!content.contains("RequestBodyFile"), "{content}");
        let validators = generated_file(&files, "validators/operations/sendupload.ts");
        assert!(!validators.contains("RequestBodyFile"), "{validators}");
        // The wrapper object is never itself validated, only its payload.
        assert!(
            !content.contains("validateSenduploadRequestBodyNote(input.body?.note,"),
            "{content}"
        );
        // A non-identifier key under an optional body takes the optional element access: `x.["k"]`
        // is not TypeScript, `x?.["k"]` is.
        assert!(
            content.contains(
                r#"  if (input.body?.["extra note"] !== undefined) {
    validateSenduploadRequestBodyExtraNote(input.body?.["extra note"], ["body", "extra note"], requestIssues);
  }"#
            ),
            "optional bracket access mismatch:\n{content}"
        );
    }

    /// A `multipart/form-data` upload whose properties are each declared with one Encoding Object `contentType`, keyed by property name.
    fn declared_part_upload_document(version: &str, parts: &[(&str, Value, &str)]) -> Value {
        let properties = parts
            .iter()
            .map(|(name, schema, _)| ((*name).to_owned(), schema.clone()))
            .collect::<serde_json::Map<_, _>>();
        let encoding = parts
            .iter()
            .map(|(name, _, content_type)| {
                ((*name).to_owned(), json!({ "contentType": content_type }))
            })
            .collect::<serde_json::Map<_, _>>();
        json!({
            "openapi": version,
            "info": { "title": "t", "version": "1" },
            "paths": { "/upload": { "post": {
                "operationId": "upload",
                "requestBody": { "required": true, "content": { "multipart/form-data": {
                    "schema": { "type": "object", "properties": properties },
                    "encoding": encoding
                } } },
                "responses": { "204": { "description": "ok" } }
            } } }
        })
    }

    #[test]
    fn an_unconstrained_part_declared_with_byte_media_only_is_a_binary_upload() {
        let document = declared_part_upload_document(
            "3.1.0",
            &[
                // OAS 3.2 §4.15.4.4: `profileImage: {}` declared `image/png`.
                ("profileImage", json!({}), "image/png"),
                (
                    "photos",
                    json!({ "type": "array", "items": {} }),
                    "image/png",
                ),
                ("scan", json!({}), "image/*"),
                (
                    "described",
                    json!({ "description": "any bytes" }),
                    "application/pdf",
                ),
                ("page", json!({}), "application/xml"),
                ("vector", json!({}), "image/svg+xml"),
                ("config", json!({}), "application/yaml"),
                ("manifest", json!({}), "application/vnd.app+yaml"),
                ("note", json!({}), "text/plain"),
                ("meta", json!({}), "application/json"),
                ("anyApplication", json!({}), "application/*"),
                ("mixed", json!({}), "text/plain, image/png"),
                (
                    "encoded",
                    json!({ "contentEncoding": "base64" }),
                    "image/png",
                ),
                ("form", json!({}), "application/x-www-form-urlencoded"),
                ("bundle", json!({}), "multipart/mixed"),
                (
                    "grid",
                    json!({ "type": "array", "items": { "type": "array", "items": {} } }),
                    "image/png",
                ),
            ],
        );
        let content = emit_validated_operation(document, "upload", true, false);
        // Only the first four parts change: an XML, SVG or YAML part is text, a range that can match JSON or text is not binary-only, nor a list mixing text with bytes, an encoded string, an urlencoded or multipart part, or an array nested in an array property, which is sent as JSON under its declared media as an array part is.
        assert!(
            content.contains(
                r#"export type UploadInput = {
  body: {
    profileImage?: Blob | File;
    photos?: (Blob | File)[];
    scan?: { body: Blob | File; contentType: string; filename?: string };
    described?: Blob | File;
    page?: unknown;
    vector?: unknown;
    config?: unknown;
    manifest?: unknown;
    note?: unknown;
    meta?: unknown;
    anyApplication?: { body: unknown; contentType: string };
    mixed?: { body: unknown; contentType: "text/plain" | "image/png" };
    encoded?: unknown;
    form?: unknown;
    bundle?: unknown;
    grid?: unknown[][];
  };
};"#
            ),
            "input type mismatch:\n{content}"
        );
        assert!(
            content.contains(
                r#"  body: multipartBody([
    { name: "profileImage", required: false, repeated: false, wrapper: false, payload: "binary", contentType: { kind: "fixed", value: "image/png" }, filename: true },
    { name: "photos", required: false, repeated: true, wrapper: false, payload: "binary", contentType: { kind: "fixed", value: "image/png" }, filename: true },
    { name: "scan", required: false, repeated: false, wrapper: true, payload: "binary", contentType: { kind: "selected", admitted: ["image/*"] }, payloads: ["binary"], filename: true },
    { name: "described", required: false, repeated: false, wrapper: false, payload: "binary", contentType: { kind: "fixed", value: "application/pdf" }, filename: true },
    { name: "page", required: false, repeated: false, wrapper: false, payload: "text", contentType: { kind: "fixed", value: "application/xml" }, filename: false },
    { name: "vector", required: false, repeated: false, wrapper: false, payload: "text", contentType: { kind: "fixed", value: "image/svg+xml" }, filename: false },
    { name: "config", required: false, repeated: false, wrapper: false, payload: "text", contentType: { kind: "fixed", value: "application/yaml" }, filename: false },
    { name: "manifest", required: false, repeated: false, wrapper: false, payload: "text", contentType: { kind: "fixed", value: "application/vnd.app+yaml" }, filename: false },
    { name: "note", required: false, repeated: false, wrapper: false, payload: "text", contentType: { kind: "fixed", value: "text/plain" }, filename: false },
    { name: "meta", required: false, repeated: false, wrapper: false, payload: "json", contentType: { kind: "fixed", value: "application/json" }, filename: false },
    { name: "anyApplication", required: false, repeated: false, wrapper: true, payload: "text", contentType: { kind: "selected", admitted: ["application/*"] }, payloads: ["text"], filename: false },
    { name: "mixed", required: false, repeated: false, wrapper: true, payload: "text", contentType: { kind: "selected", admitted: ["text/plain", "image/png"] }, payloads: ["text", "text"], filename: false },
    { name: "encoded", required: false, repeated: false, wrapper: false, payload: "text", contentType: { kind: "fixed", value: "image/png" }, filename: false },
    { name: "form", required: false, repeated: false, wrapper: false, payload: "text", contentType: { kind: "fixed", value: "application/x-www-form-urlencoded" }, filename: false },
    { name: "bundle", required: false, repeated: false, wrapper: false, payload: "text", contentType: { kind: "fixed", value: "multipart/mixed" }, filename: false },
    { name: "grid", required: false, repeated: true, wrapper: false, payload: "json", contentType: { kind: "fixed", value: "image/png" }, filename: false },
  ]),"#
            ),
            "descriptor mismatch:\n{content}"
        );
        // A binary upload carries no schema value, so its validator is neither imported nor called.
        assert!(
            content.contains(
                "import { validateUploadRequestBodyAnyApplication, validateUploadRequestBodyBundle, validateUploadRequestBodyConfig, validateUploadRequestBodyEncoded, validateUploadRequestBodyForm, validateUploadRequestBodyGrid, validateUploadRequestBodyManifest, validateUploadRequestBodyMeta, validateUploadRequestBodyMixed, validateUploadRequestBodyNote, validateUploadRequestBodyPage, validateUploadRequestBodyVector } from \"../../validators/operations/upload.js\";"
            ),
            "validator imports mismatch:\n{content}"
        );
    }

    #[test]
    fn a_yaml_or_json_text_sequence_part_stays_text() {
        // Legacy YAML spellings and the JSON text sequence families are textual structured media, so an unconstrained part declared with one is a value sent as text, not an upload.
        let document = declared_part_upload_document(
            "3.1.0",
            &[
                ("legacyConfig", json!({}), "application/x-yaml"),
                ("events", json!({}), "application/jsonl"),
                ("records", json!({}), "application/x-ndjson"),
                ("sequence", json!({}), "application/json-seq"),
                ("features", json!({}), "application/geo+json-seq"),
            ],
        );
        let content = emit_validated_operation(document, "upload", true, false);
        assert!(
            content.contains(
                r#"  body: multipartBody([
    { name: "legacyConfig", required: false, repeated: false, wrapper: false, payload: "text", contentType: { kind: "fixed", value: "application/x-yaml" }, filename: false },
    { name: "events", required: false, repeated: false, wrapper: false, payload: "text", contentType: { kind: "fixed", value: "application/jsonl" }, filename: false },
    { name: "records", required: false, repeated: false, wrapper: false, payload: "text", contentType: { kind: "fixed", value: "application/x-ndjson" }, filename: false },
    { name: "sequence", required: false, repeated: false, wrapper: false, payload: "text", contentType: { kind: "fixed", value: "application/json-seq" }, filename: false },
    { name: "features", required: false, repeated: false, wrapper: false, payload: "text", contentType: { kind: "fixed", value: "application/geo+json-seq" }, filename: false },
  ]),"#
            ) && content.contains(
                "  body: {\n    legacyConfig?: unknown;\n    events?: unknown;\n    records?: unknown;\n    sequence?: unknown;\n    features?: unknown;\n  };"
            ),
            "{content}"
        );
    }

    #[test]
    fn a_single_multipart_key_with_parameters_names_its_media_to_the_encoder() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": { "/upload": { "post": {
                "operationId": "upload",
                "requestBody": { "required": true, "content": { "multipart/form-data; charset=UTF-8": {
                    "schema": { "type": "object", "properties": { "note": { "type": "string" } } }
                } } },
                "responses": { "204": { "description": "ok" } }
            } } }
        });
        let content = emit_validated_operation(document, "upload", true, false);
        assert!(
            content.contains(
                r#"  body: multipartBody([
    { name: "note", required: false, repeated: false, wrapper: false, payload: "text", contentType: { kind: "fixed", value: "text/plain" }, filename: false },
  ], "multipart/form-data;charset=utf-8"),"#
            ),
            "{content}"
        );
    }

    #[test]
    fn a_typeless_byte_format_part_stays_an_encoded_string() {
        // `format: byte` is the base64-encoded string spelling, so like `contentEncoding` it keeps a typeless part a value sent as text.
        for version in ["3.0.3", "3.1.0"] {
            let document = declared_part_upload_document(
                version,
                &[
                    ("logo", json!({ "format": "byte" }), "image/png"),
                    // Reached through a conjunction's branch, as `contentEncoding` is.
                    (
                        "wrapped",
                        json!({ "allOf": [{ "format": "byte" }, { "description": "logo" }] }),
                        "image/png",
                    ),
                ],
            );
            let content = emit_validated_operation(document, "upload", true, false);
            assert!(
                content.contains("    logo?: unknown;\n    wrapped?: unknown;\n")
                    && content.contains(
                        r#"    { name: "logo", required: false, repeated: false, wrapper: false, payload: "text", contentType: { kind: "fixed", value: "image/png" }, filename: false },
    { name: "wrapped", required: false, repeated: false, wrapper: false, payload: "text", contentType: { kind: "fixed", value: "image/png" }, filename: false },"#
                    ),
                "{version}:\n{content}"
            );
        }
    }

    #[test]
    fn a_textual_application_or_message_part_stays_text() {
        let document = declared_part_upload_document(
            "3.1.0",
            &[
                ("script", json!({}), "application/javascript"),
                ("legacyScript", json!({}), "application/ecmascript"),
                ("query", json!({}), "application/sql"),
                ("graph", json!({}), "application/graphql"),
                ("settings", json!({}), "application/toml"),
                ("doctype", json!({}), "application/xml-dtd"),
                ("mail", json!({}), "message/rfc822"),
                ("anyMessage", json!({}), "message/*"),
            ],
        );
        let content = emit_validated_operation(document, "upload", true, false);
        let fixed = |name: &str, media: &str| {
            format!(
                "    {{ name: \"{name}\", required: false, repeated: false, wrapper: false, payload: \"text\", contentType: {{ kind: \"fixed\", value: \"{media}\" }}, filename: false }},\n"
            )
        };
        let expected = [
            fixed("script", "application/javascript"),
            fixed("legacyScript", "application/ecmascript"),
            fixed("query", "application/sql"),
            fixed("graph", "application/graphql"),
            fixed("settings", "application/toml"),
            fixed("doctype", "application/xml-dtd"),
            fixed("mail", "message/rfc822"),
            "    { name: \"anyMessage\", required: false, repeated: false, wrapper: true, payload: \"text\", contentType: { kind: \"selected\", admitted: [\"message/*\"] }, payloads: [\"text\"], filename: false },\n".to_owned(),
        ]
        .concat();
        assert!(content.contains(&expected), "{expected}\n{content}");
    }

    #[test]
    fn a_media_range_is_byte_media_only_when_it_cannot_match_text() {
        let document = declared_part_upload_document(
            "3.1.0",
            &[
                ("anything", json!({}), "*/*"),
                ("anyText", json!({}), "text/*"),
                ("anyMultipart", json!({}), "multipart/*"),
                ("anyApplication", json!({}), "application/*"),
                ("anyImage", json!({}), "image/*"),
            ],
        );
        let content = emit_validated_operation(document, "upload", true, false);
        let range = |name: &str, media: &str, payload: &str, filename: bool| {
            format!(
                "    {{ name: \"{name}\", required: false, repeated: false, wrapper: true, payload: \"{payload}\", contentType: {{ kind: \"selected\", admitted: [\"{media}\"] }}, payloads: [\"{payload}\"], filename: {filename} }},\n"
            )
        };
        let expected = [
            range("anything", "*/*", "text", false),
            range("anyText", "text/*", "text", false),
            range("anyMultipart", "multipart/*", "text", false),
            range("anyApplication", "application/*", "text", false),
            range("anyImage", "image/*", "binary", true),
        ]
        .concat();
        assert!(content.contains(&expected), "{expected}\n{content}");
    }

    #[test]
    fn a_byte_media_part_is_a_binary_upload_in_every_version() {
        for version in ["3.0.3", "3.1.0", "3.2.0"] {
            let document =
                declared_part_upload_document(version, &[("profileImage", json!({}), "image/png")]);
            let content = emit_validated_operation(document, "upload", true, false);
            assert!(
                content.contains("    profileImage?: Blob | File;\n")
                    && content.contains(
                        r#"    { name: "profileImage", required: false, repeated: false, wrapper: false, payload: "binary", contentType: { kind: "fixed", value: "image/png" }, filename: true },"#
                    ),
                "{version}:\n{content}"
            );
        }
    }

    /// A `multipart/form-data` response declaring an image part, an array of image parts, an XML part and an encoded part, each through its Encoding Object `contentType`.
    fn declared_part_response_document(version: &str) -> Value {
        json!({
            "openapi": version,
            "info": { "title": "t", "version": "1" },
            "paths": { "/album": { "get": {
                "operationId": "album",
                "responses": { "200": { "description": "ok", "content": { "multipart/form-data": {
                    "schema": { "type": "object", "properties": {
                        "cover": {},
                        "pages": { "type": "array", "items": {} },
                        "caption": {},
                        "thumbnail": { "contentEncoding": "base64" }
                    } },
                    "encoding": {
                        "cover": { "contentType": "image/png" },
                        "pages": { "contentType": "image/*" },
                        "caption": { "contentType": "application/xml" },
                        "thumbnail": { "contentType": "image/png" }
                    }
                } } } }
            } } }
        })
    }

    #[test]
    fn a_byte_media_response_part_decodes_as_bytes() {
        // OpenAPI 3.2 is the first version whose response Encoding Objects are read, so a 3.1 document keeps every unconstrained part `wire`, typed `unknown`.
        for (version, cover, pages) in [
            (
                "3.2.0",
                ("Uint8Array", "binary"),
                ("Uint8Array[]", "binary"),
            ),
            ("3.1.0", ("unknown", "wire"), ("unknown[]", "wire")),
        ] {
            let (files, diagnostics) =
                emit_validated_files(&declared_part_response_document(version), false, true);
            let older = version != "3.2.0";
            assert_eq!(
                diagnostics
                    .iter()
                    .map(|diagnostic| (diagnostic.code, diagnostic.json_pointer.as_deref()))
                    .collect::<Vec<_>>(),
                if older {
                    vec![(
                        "OASTS2201",
                        Some(
                            "/paths/~1album/get/responses/200/content/multipart~1form-data/encoding",
                        ),
                    )]
                } else {
                    Vec::new()
                },
                "{version}"
            );
            let content = operation_file(&files, "album");
            let data = format!(
                "data: {{\n    cover?: {};\n    pages?: {};\n    caption?: unknown;\n    thumbnail?: unknown;\n    [key: string]: unknown;\n  }};",
                cover.0, pages.0
            );
            let plan = format!(
                "plan: {{ parts: [{{ name: \"cover\", payload: \"{}\", repeated: false }}, {{ name: \"pages\", payload: \"{}\", repeated: true }}, {{ name: \"caption\", payload: \"wire\", repeated: false }}, {{ name: \"thumbnail\", payload: \"wire\", repeated: false }}], additional: {{ payload: \"wire\", repeated: false }} }}",
                cover.1, pages.1
            );
            assert!(
                content.contains(&data) && content.contains(&plan),
                "{version}:\n{data}\n{plan}\n{content}"
            );
        }
    }

    #[test]
    fn a_part_schema_the_projection_cannot_read_keeps_its_value_type() {
        // `type: [string, array]` lowers its `array` member to `unknown` (OASTS2201), so the part admits a string and an unread shape rather than every value, and neither the request field nor the response part becomes bytes.
        let part = json!({ "type": ["string", "array"] });
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "paths": { "/album": { "post": {
                "operationId": "album",
                "requestBody": { "required": true, "content": { "multipart/form-data": {
                    "schema": { "type": "object", "properties": { "cover": part } },
                    "encoding": { "cover": { "contentType": "image/png" } }
                } } },
                "responses": { "200": { "description": "ok", "content": { "multipart/form-data": {
                    "schema": { "type": "object", "properties": { "cover": part } },
                    "encoding": { "cover": { "contentType": "image/png" } }
                } } } }
            } } }
        });
        let (files, diagnostics) = emit_validated_files(&document, true, false);
        // The unread member also has no validator (OASTS6003); only the type and the wire plan are under test here.
        assert!(
            diagnostics
                .iter()
                .all(|diagnostic| matches!(diagnostic.code, "OASTS2201" | "OASTS6003")),
            "{diagnostics:#?}"
        );
        let content = operation_file(&files, "album");
        assert!(
            content.contains("  body: {\n    cover?: string | unknown;\n  };")
                && content.contains(
                    r#"    { name: "cover", required: false, repeated: false, wrapper: false, payload: "text", contentType: { kind: "fixed", value: "image/png" }, filename: false },"#
                )
                && content.contains(r#"plan: { parts: [{ name: "cover", payload: "text", repeated: false }]"#),
            "{content}"
        );
    }

    #[test]
    fn a_byte_media_urlencoded_field_stays_text() {
        // OAS 3.0 gives an unconstrained urlencoded field the text default, so only the multipart scope of the byte-media rule keeps it a string.
        let document = json!({
            "openapi": "3.0.3",
            "info": { "title": "t", "version": "1" },
            "paths": { "/submit": { "post": {
                "operationId": "submit",
                "requestBody": { "required": true, "content": { "application/x-www-form-urlencoded": {
                    "schema": { "type": "object", "properties": { "logo": {} } },
                    "encoding": { "logo": { "contentType": "image/png" } }
                } } },
                "responses": { "204": { "description": "ok" } }
            } } }
        });
        let content = emit_validated_operation(document, "submit", true, false);
        assert!(
            content.contains("    logo?: unknown;\n")
                && content
                    .contains(r#"    { name: "logo", required: false, payloads: ["text"] },"#),
            "{content}"
        );
    }

    #[test]
    fn a_repeated_wrapped_multipart_field_validates_the_wrapper_bodies() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/upload": {
                    "post": {
                        "operationId": "upload",
                        "requestBody": {
                            "required": true,
                            "content": {
                                "multipart/form-data": {
                                    "schema": {
                                        "type": "object",
                                        "required": ["metas"],
                                        "properties": {
                                            "metas": {
                                                "type": "array",
                                                "items": {
                                                    "type": "object",
                                                    "properties": { "tag": { "type": "string" } }
                                                }
                                            }
                                        }
                                    },
                                    "encoding": {
                                        "metas": {
                                            "contentType": "application/json, application/cbor"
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
        let content = emit_validated_operation(document, "upload", true, false);

        assert!(
            content.contains(
                "validateUploadRequestBodyMetas(input.body.metas?.map((item) => item?.body), [\"body\", \"metas\"], requestIssues);"
            ),
            "repeated wrapper validation mismatch:\n{content}"
        );
    }

    #[test]
    fn an_optional_repeated_wrapped_form_field_validates_when_present() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/submit": {
                    "post": {
                        "operationId": "submit",
                        "requestBody": {
                            "required": true,
                            "content": {
                                "application/x-www-form-urlencoded": {
                                    "schema": {
                                        "type": "object",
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
                    }
                }
            }
        });
        let content = emit_validated_operation(document, "submit", true, false);

        assert!(
            content.contains(
                "input.body.dates?.map((item) => item?.body), [\"body\", \"dates\"], requestIssues);"
            ),
            "optional repeated wrapper validation mismatch:\n{content}"
        );
    }

    #[test]
    fn a_discriminated_body_validates_its_json_arm_under_the_content_type() {
        let content =
            emit_validated_operation(non_json_bodies_document(), "sendeither", true, false);
        // The arm is selected by `contentType`, not by presence — the test already implies the body
        // is there — and the payload sits under `.body`, mirroring the response side.
        assert!(
            content.contains(
                r#"  const requestIssues: Issue[] = [];
  if (input.body?.contentType === "application/json") {
    validateSendeitherRequestBody(input.body.body, ["body", "body"], requestIssues);
  }
"#
            ),
            "discriminated checks mismatch:\n{content}"
        );
        // A lone JSON arm keeps the bare name, and the `text/plain` arm carries no validator at all.
        assert!(!content.contains("TextPlain"), "{content}");
    }

    /// The request checks of one emitted operation, between the issue list and its verdict.
    fn request_check_block(content: &str) -> Option<String> {
        let open = "  const requestIssues: Issue[] = [];\n";
        let start = content.find(open).map(|start| start + open.len());
        let end = content.find("  if (requestIssues.length > 0) {");
        start
            .zip(end)
            .map(|(start, end)| content[start..end].to_owned())
    }

    fn exported_validators(files: &[GeneratedFile], directory: &str, stem: &str) -> Vec<String> {
        generated_file(files, &format!("{directory}/operations/{stem}.ts"))
            .lines()
            .filter_map(|line| line.strip_prefix("export function "))
            .filter_map(|line| line.split_once('(').map(|(name, _)| name.to_owned()))
            .collect()
    }

    #[test]
    fn a_discriminated_body_checks_its_form_arms_as_their_own_bodies() {
        // Each form arm is checked field by field under its own `contentType` test, as that media is when it is the only one; the payload is read through, so it is tested for `null`, and inside the arm a field is guarded by its own `required` alone.
        // The test is optional-chained whether or not the body is required, and the JSON arm keeps its bare name.
        let field = json!({ "type": "string", "maxLength": 3 });
        let mut document = json!({
            "openapi": "3.1.2",
            "info": { "title": "t", "version": "1" },
            "paths": { "/arms": { "post": {
                "operationId": "upload",
                "requestBody": { "required": true, "content": {
                    "application/json": { "schema": {
                        "type": "object", "required": ["name"], "properties": { "name": field }
                    } },
                    "multipart/form-data": { "schema": {
                        "type": "object",
                        "required": ["name"],
                        "properties": {
                            "name": field,
                            "note": { "type": "string", "minLength": 2 },
                            "file": { "type": "string", "format": "binary" }
                        }
                    } },
                    "application/x-www-form-urlencoded": { "schema": {
                        "type": "object", "required": ["name"], "properties": { "name": field }
                    } },
                    "text/plain": { "schema": { "type": "string", "maxLength": 3 } }
                } },
                "responses": { "204": { "description": "ok" } }
            } } }
        });
        let expected = concat!(
            "  if (input.body?.contentType === \"application/json\") {\n",
            "    validateUploadRequestBody(input.body.body, [\"body\", \"body\"], requestIssues);\n",
            "  }\n",
            "  if (input.body?.contentType === \"application/x-www-form-urlencoded\" && input.body.body != null) {\n",
            "    validateUploadRequestBodyApplicationXWwwFormUrlencodedName(input.body.body.name, [\"body\", \"body\", \"name\"], requestIssues);\n",
            "  }\n",
            "  if (input.body?.contentType === \"multipart/form-data\" && input.body.body != null) {\n",
            "    validateUploadRequestBodyMultipartFormDataName(input.body.body.name, [\"body\", \"body\", \"name\"], requestIssues);\n",
            "    if (input.body.body.note !== undefined) {\n",
            "      validateUploadRequestBodyMultipartFormDataNote(input.body.body.note, [\"body\", \"body\", \"note\"], requestIssues);\n",
            "    }\n",
            "  }\n",
        );
        for required in [true, false] {
            document["paths"]["/arms"]["post"]["requestBody"]["required"] = json!(required);
            for (engine, directory) in [("generated", "validators"), ("zod", "zod")] {
                let (files, diagnostics) = emit_validation_files(&document, true, false, engine);
                assert!(diagnostics.is_empty(), "{diagnostics:#?}");
                assert_eq!(
                    request_check_block(&operation_file(&files, "upload")).as_deref(),
                    Some(expected),
                    "{engine} required={required}"
                );
                assert_eq!(
                    exported_validators(&files, directory, "upload"),
                    [
                        "validateUploadRequestBody",
                        "validateUploadRequestBodyApplicationXWwwFormUrlencodedName",
                        "validateUploadRequestBodyMultipartFormDataName",
                        "validateUploadRequestBodyMultipartFormDataNote",
                    ],
                    "{engine} required={required}"
                );
            }
        }
    }

    #[test]
    fn a_discriminated_body_checks_its_positional_arms_inside_their_own_blocks() {
        // Each positional arm reads its slots, its rest and its parts from the arm's payload, inside its own block, so two arms each declare their own `bodyItems`.
        let arm = |prefix: Value| {
            json!({ "schema": {
                "type": "array",
                "minItems": 2,
                "prefixItems": prefix,
                "items": { "type": "string", "minLength": 4 }
            } })
        };
        let document = positional_document(
            json!({
                "application/json": { "schema": { "type": "object" } },
                "multipart/mixed": arm(json!([
                    { "type": "string", "maxLength": 3 },
                    { "type": "string", "pattern": "^x$" }
                ])),
                "multipart/related": arm(json!([{ "type": "string", "maxLength": 3 }]))
            }),
            json!({}),
        );
        for (engine, directory) in [("generated", "validators"), ("zod", "zod")] {
            let (files, diagnostics) = emit_validation_files(&document, true, false, engine);
            assert!(diagnostics.is_empty(), "{diagnostics:#?}");
            assert_eq!(
                request_check_block(&operation_file(&files, "upload")).as_deref(),
                Some(concat!(
                    "  if (input.body?.contentType === \"application/json\") {\n",
                    "    validateUploadRequestBody(input.body.body, [\"body\", \"body\"], requestIssues);\n",
                    "  }\n",
                    "  if (input.body?.contentType === \"multipart/mixed\" && input.body.body != null) {\n",
                    "    validateUploadRequestBodyMultipartMixedItem0(input.body.body[0], [\"body\", \"body\", 0], requestIssues);\n",
                    "    validateUploadRequestBodyMultipartMixedItem1(input.body.body[1], [\"body\", \"body\", 1], requestIssues);\n",
                    "    const [, , ...bodyItems] = input.body.body;\n",
                    "    for (const [index, item] of bodyItems.entries()) {\n",
                    "      validateUploadRequestBodyMultipartMixedItems(item, [\"body\", \"body\", 2 + index], requestIssues);\n",
                    "    }\n",
                    "    validateUploadRequestBodyMultipartMixedParts(positionalPartValues(input.body.body, [{ wrapped: false }, { wrapped: false }], { wrapped: false }), [\"body\", \"body\"], requestIssues);\n",
                    "  }\n",
                    "  if (input.body?.contentType === \"multipart/related\" && input.body.body != null) {\n",
                    "    validateUploadRequestBodyMultipartRelatedItem0(input.body.body[0], [\"body\", \"body\", 0], requestIssues);\n",
                    "    const [, ...bodyItems] = input.body.body;\n",
                    "    for (const [index, item] of bodyItems.entries()) {\n",
                    "      validateUploadRequestBodyMultipartRelatedItems(item, [\"body\", \"body\", 1 + index], requestIssues);\n",
                    "    }\n",
                    "    validateUploadRequestBodyMultipartRelatedParts(positionalPartValues(input.body.body, [{ wrapped: false }], { wrapped: false }), [\"body\", \"body\"], requestIssues);\n",
                    "  }\n",
                )),
                "{engine}"
            );
            assert_eq!(
                exported_validators(&files, directory, "upload").len(),
                8,
                "{engine}"
            );
        }
    }

    #[test]
    fn a_form_or_positional_arm_beside_a_media_range_is_declared_but_not_called() {
        // Beside a range every arm's `contentType` is typed `string`, so its test narrows nothing and a member read through the payload would not compile; the JSON arm, passed whole, keeps its check, and every validator is still declared for direct use.
        let document = positional_document(
            json!({
                "application/json": { "schema": { "type": "object" } },
                "image/*": {},
                "multipart/form-data": { "schema": {
                    "type": "object",
                    "required": ["caption"],
                    "properties": { "caption": { "type": "string", "maxLength": 3 } }
                } },
                "multipart/mixed": { "schema": {
                    "type": "array",
                    "prefixItems": [{ "type": "string", "maxLength": 3 }]
                } }
            }),
            json!({}),
        );
        for (engine, directory) in [("generated", "validators"), ("zod", "zod")] {
            let (files, diagnostics) = emit_validation_files(&document, true, false, engine);
            assert!(diagnostics.is_empty(), "{diagnostics:#?}");
            assert_eq!(
                request_check_block(&operation_file(&files, "upload")).as_deref(),
                Some(concat!(
                    "  if (input.body?.contentType === \"application/json\") {\n",
                    "    validateUploadRequestBody(input.body.body, [\"body\", \"body\"], requestIssues);\n",
                    "  }\n",
                )),
                "{engine}"
            );
            assert_eq!(
                exported_validators(&files, directory, "upload"),
                [
                    "validateUploadRequestBody",
                    "validateUploadRequestBodyMultipartFormDataCaption",
                    "validateUploadRequestBodyMultipartMixedItem0",
                ],
                "{engine}"
            );
        }
    }

    #[test]
    fn an_arm_name_another_arm_already_took_is_bumped_and_a_json_arm_keeps_its_own() {
        // `multipart/form-data` with a field `json` derives the name the `multipart/form-data+json` arm already has, though it sorts first; the JSON arm keeps its name and the field's is bumped.
        let document = json!({
            "openapi": "3.1.2",
            "info": { "title": "t", "version": "1" },
            "paths": { "/arms": { "post": {
                "operationId": "upload",
                "requestBody": { "required": true, "content": {
                    "application/json": { "schema": { "type": "object" } },
                    "multipart/form-data": { "schema": {
                        "type": "object", "properties": { "json": { "type": "string" } }
                    } },
                    "multipart/form-data+json": { "schema": { "type": "object" } }
                } },
                "responses": { "204": { "description": "ok" } }
            } } }
        });
        let (files, diagnostics) = emit_validated_files(&document, true, false);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert_eq!(
            request_check_block(&operation_file(&files, "upload")).as_deref(),
            Some(concat!(
                "  if (input.body?.contentType === \"application/json\") {\n",
                "    validateUploadRequestBodyApplicationJson(input.body.body, [\"body\", \"body\"], requestIssues);\n",
                "  }\n",
                "  if (input.body?.contentType === \"multipart/form-data\" && input.body.body != null) {\n",
                "    if (input.body.body.json !== undefined) {\n",
                "      validateUploadRequestBodyMultipartFormDataJson2(input.body.body.json, [\"body\", \"body\", \"json\"], requestIssues);\n",
                "    }\n",
                "  }\n",
                "  if (input.body?.contentType === \"multipart/form-data+json\") {\n",
                "    validateUploadRequestBodyMultipartFormDataJson(input.body.body, [\"body\", \"body\"], requestIssues);\n",
                "  }\n",
            ))
        );
    }

    #[test]
    fn every_request_body_validator_the_client_calls_is_declared() {
        // The invariant the shared position function exists to hold: the client emits the calls and
        // the validators artifact emits the declarations, from one derivation. A drift between them
        // emits TypeScript that imports a function nobody exported.
        let (files, diagnostics) = emit_validated_files(&non_json_bodies_document(), true, false);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        /// Every `RequestBody` validator name following `marker` in `content`.
        fn names(content: &str, marker: &str) -> BTreeSet<String> {
            content
                .match_indices(marker)
                .map(|(index, _)| {
                    let rest = &content[index + marker.len()..];
                    let end = rest
                        .find(|byte: char| !byte.is_ascii_alphanumeric())
                        .unwrap_or(rest.len());
                    rest[..end].to_owned()
                })
                .filter(|name| name.contains("RequestBody"))
                .collect()
        }
        let mut called = BTreeSet::new();
        let mut declared = BTreeSet::new();
        for file in &files {
            if file.relative_path.starts_with("client/operations/") {
                called.extend(names(&file.content, "validate"));
            } else if file.relative_path.starts_with("validators/operations/") {
                declared.extend(names(&file.content, "export function validate"));
            }
        }
        // Pinned by count, not just non-emptiness: a subset check passes vacuously if a change ever
        // drops every body position, which is the regression this test exists to catch. Four form
        // fields, three multipart fields, one discriminated JSON arm.
        assert_eq!(called.len(), 8, "{called:?}");
        // Computed eagerly rather than inside the message: an argument only evaluated on failure is
        // never executed by a passing run, and would read as a permanently uncovered line.
        let undeclared = called.difference(&declared).collect::<Vec<_>>();
        assert!(
            undeclared.is_empty(),
            "client calls validators nobody declared: {undeclared:?}"
        );
    }

    /// `text/json` is an ordinary `text/*` media, so it must emit exactly what `text/plain` emits.
    ///
    /// It used to emit something else: the compiler's JSON test accepted `text/json` while
    /// `build_body_plan` did not, so the body rendered `string` while a validator was still
    /// exported for the declared schema — an export nothing could call, because validating a
    /// string against that schema would check the wrong value. Asserting equality against
    /// `text/plain` rather than asserting the absence of that export is deliberate: it pins the
    /// two paths together, so a future rule that special-cases `text/json` again fails here
    /// whichever direction it drifts.
    #[test]
    fn a_text_json_body_emits_exactly_what_a_text_plain_body_emits() {
        let document = |media: &str| {
            json!({
                "openapi": "3.1.0",
                "info": { "title": "t", "version": "1" },
                "paths": { "/json": { "post": {
                    "operationId": "sendtext",
                    "requestBody": {
                        "required": true,
                        "content": { media: { "schema": { "type": "string" } } }
                    },
                    "responses": { "204": { "description": "ok" } }
                } } }
            })
        };

        let (json_files, json_diagnostics) =
            emit_validated_files(&document("text/json"), true, false);
        let (plain_files, plain_diagnostics) =
            emit_validated_files(&document("text/plain"), true, false);

        assert!(json_diagnostics.is_empty(), "{json_diagnostics:#?}");
        assert!(plain_diagnostics.is_empty(), "{plain_diagnostics:#?}");
        assert_eq!(
            json_files
                .iter()
                .map(|file| file.relative_path.as_str())
                .collect::<Vec<_>>(),
            plain_files
                .iter()
                .map(|file| file.relative_path.as_str())
                .collect::<Vec<_>>()
        );
        // The provenance header carries a digest of the document's own bytes, which differ by the
        // media string under test and nothing else.
        let without_digest = |content: String| {
            content
                .lines()
                .filter(|line| !line.starts_with("// Source digest:"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert_eq!(
            without_digest(
                operation_file(&json_files, "sendtext").replace("text/json", "text/plain")
            ),
            without_digest(operation_file(&plain_files, "sendtext"))
        );
    }

    #[test]
    fn request_validation_binds_a_cookie_parameter() {
        // A cookie parameter is a first-class fetch-client parameter: its request binding validates
        // it in declared order under the `cookie` input group, after the query parameter.
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/things": {
                    "get": {
                        "operationId": "listthing",
                        "parameters": [
                            { "name": "limit", "in": "query", "required": false, "schema": { "type": "integer", "minimum": 1 } },
                            { "name": "session", "in": "cookie", "required": false, "schema": { "type": "string" } }
                        ],
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });
        let (files, diagnostics) = emit_validated_files(&document, true, false);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let content = operation_file(&files, "listthing");
        assert!(
            content.contains(
                r#"  const requestIssues: Issue[] = [];
  if (input.query?.limit !== undefined) {
    validateListthingQueryLimit(input.query?.limit, ["query", "limit"], requestIssues);
  }
  if (input.cookie?.session !== undefined) {
    validateListthingCookieSession(input.cookie?.session, ["cookie", "session"], requestIssues);
  }
  if (requestIssues.length > 0) {
    return { outcome: "request-validation", ok: false, issues: requestIssues };
  }
  return execute<ListthingResult>(transport, descriptor, input, args[0]);"#
            ),
            "request block mismatch:\n{content}"
        );
        assert!(content.contains("validateListthingCookieSession"));
    }

    #[test]
    fn a_response_with_no_json_media_binds_no_body_validator() {
        // A payload branch whose declared media is text only: there is no JSON schema to check, so
        // the branch contributes no body validator — but its header validator still binds, which is
        // what keeps the branch in the emitted check list at all.
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/note": {
                    "get": {
                        "operationId": "readnote",
                        "responses": {
                            "200": {
                                "description": "ok",
                                "headers": { "X-Trace": { "schema": { "type": "string" } } },
                                "content": { "text/plain": { "schema": { "type": "string" } } }
                            }
                        }
                    }
                }
            }
        });
        let content = emit_validated_operation(document, "readnote", false, true);
        assert!(
            content.contains(
                r#"  if (result.outcome === 200) {
    const responseIssues: Issue[] = [];
    validateReadnoteResponse200Headers(result.meta.headers, [], responseIssues);"#
            ),
            "response block mismatch:\n{content}"
        );
        assert!(
            !content.contains("validateReadnoteResponse200("),
            "{content}"
        );
    }

    #[test]
    fn a_discriminated_branch_validates_against_the_matched_media_entry() {
        // One JSON entry beside a text entry: the validator name and schema are unchanged, and the
        // call is gated on the entry that was actually selected rather than skipped entirely.
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/thing": {
                    "get": {
                        "operationId": "readthing",
                        "responses": {
                            "200": {
                                "description": "ok",
                                "content": {
                                    "application/json": { "schema": { "type": "object", "properties": { "id": { "type": "string" } } } },
                                    "text/plain": { "schema": { "type": "string" } }
                                }
                            }
                        }
                    }
                }
            }
        });
        let (files, diagnostics) = emit_validated_files(&document, false, true);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let content = operation_file(&files, "readthing");
        assert!(
            content.contains(
                r#"  if (result.outcome === 200) {
    const responseIssues: Issue[] = [];
    if (result.contentType === "application/json") {
      validateReadthingResponse200(result.data, [], responseIssues);
    }"#
            ),
            "response block mismatch:\n{content}"
        );
        let validators = generated_file(&files, "validators/operations/readthing.ts");
        assert!(
            validators.contains("export function validateReadthingResponse200("),
            "{validators}"
        );
        assert!(
            !validators.contains("validateReadthingResponse200ApplicationJson"),
            "{validators}"
        );
    }

    #[test]
    fn two_json_entries_each_validate_under_their_own_content_type() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/thing": {
                    "get": {
                        "operationId": "readthing",
                        "responses": {
                            "default": {
                                "description": "any",
                                "content": {
                                    "application/json": { "schema": { "type": "object", "properties": { "id": { "type": "string" } } } },
                                    "application/vnd.api+json": { "schema": { "type": "object", "properties": { "code": { "type": "integer" } } } }
                                }
                            }
                        }
                    }
                }
            }
        });
        let content = emit_validated_operation(document, "readthing", false, true);
        // A `default` branch spans both sides, so each media arm still selects on `ok`.
        assert!(
            content.contains(
                r#"    if (result.contentType === "application/json") {
      if (result.ok) {
        validateReadthingResponseDefaultApplicationJson(result.data, [], responseIssues);
      } else {
        validateReadthingResponseDefaultApplicationJson(result.error, [], responseIssues);
      }
    } else if (result.contentType === "application/vnd.api+json") {
      if (result.ok) {
        validateReadthingResponseDefaultApplicationVndApiJson(result.data, [], responseIssues);
      } else {
        validateReadthingResponseDefaultApplicationVndApiJson(result.error, [], responseIssues);
      }
    }"#
            ),
            "response block mismatch:\n{content}"
        );
        assert!(
            content.contains(
                "import { validateReadthingResponseDefaultApplicationJson, validateReadthingResponseDefaultApplicationVndApiJson } from \"../../validators/operations/readthing.js\";"
            ),
            "{content}"
        );
    }

    fn colliding_response_media_document() -> Value {
        json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/thing": {
                    "get": {
                        "operationId": "readthing",
                        "responses": {
                            "200": {
                                "description": "ok",
                                "content": {
                                    "application/json;a-b=1": { "schema": { "type": "string" } },
                                    "application/json;a.b=1": { "schema": { "type": "boolean" } }
                                }
                            }
                        }
                    }
                }
            }
        })
    }

    #[test]
    fn colliding_media_calls_match_generated_validator_declarations() {
        let (files, diagnostics) =
            emit_validated_files(&colliding_response_media_document(), false, true);
        assert!(
            diagnostics
                .iter()
                .all(|diagnostic| diagnostic.severity != Severity::Error),
            "{diagnostics:#?}"
        );
        let collision = diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "OASTS6001")
            .expect("media alias warning");
        assert_eq!(collision.severity, Severity::Warning);
        assert!(collision.message.contains("application/json;a-b=1"));
        assert!(collision.message.contains("application/json;a.b=1"));
        assert!(
            collision
                .message
                .contains("ReadthingResponse200ApplicationJsonAB12")
        );

        let client = operation_file(&files, "readthing");
        let validators = generated_file(&files, "validators/operations/readthing.ts");
        for name in [
            "validateReadthingResponse200ApplicationJsonAB1",
            "validateReadthingResponse200ApplicationJsonAB12",
        ] {
            assert!(client.contains(&format!("{name}(result.data")), "{client}");
            assert!(
                validators.contains(&format!("export function {name}(")),
                "{validators}"
            );
        }
    }

    #[test]
    fn colliding_media_calls_match_zod_declarations() {
        let (files, diagnostics) =
            emit_validation_files(&colliding_response_media_document(), false, true, "zod");
        assert!(
            diagnostics
                .iter()
                .all(|diagnostic| diagnostic.severity != Severity::Error),
            "{diagnostics:#?}"
        );
        let collision = diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "OASTS6001")
            .expect("media alias warning");
        assert_eq!(collision.severity, Severity::Warning);
        assert!(
            collision
                .message
                .contains("ReadthingResponse200ApplicationJsonAB12")
        );

        let client = operation_file(&files, "readthing");
        let zod = generated_file(&files, "zod/operations/readthing.ts");
        for name in [
            "validateReadthingResponse200ApplicationJsonAB1",
            "validateReadthingResponse200ApplicationJsonAB12",
        ] {
            assert!(client.contains(&format!("{name}(result.data")), "{client}");
            assert!(zod.contains(&format!("export function {name}(")), "{zod}");
        }
    }

    #[test]
    fn three_colliding_media_calls_increment_without_reusing_an_alias() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/thing": {
                    "get": {
                        "operationId": "readthing",
                        "responses": {
                            "200": {
                                "description": "ok",
                                "content": {
                                    "application/json;a-b=1": { "schema": { "type": "string" } },
                                    "application/json;a.b=1": { "schema": { "type": "boolean" } },
                                    "application/json;a+b=1": { "schema": { "type": "integer" } }
                                }
                            }
                        }
                    }
                }
            }
        });
        let (files, diagnostics) = emit_validated_files(&document, false, true);
        assert!(
            diagnostics
                .iter()
                .all(|diagnostic| diagnostic.severity != Severity::Error),
            "{diagnostics:#?}"
        );
        assert_eq!(
            diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.code == "OASTS6001")
                .count(),
            2,
            "{diagnostics:#?}"
        );
        let client = operation_file(&files, "readthing");
        let validators = generated_file(&files, "validators/operations/readthing.ts");
        for name in [
            "validateReadthingResponse200ApplicationJsonAB1",
            "validateReadthingResponse200ApplicationJsonAB12",
            "validateReadthingResponse200ApplicationJsonAB13",
        ] {
            assert!(client.contains(&format!("{name}(result.data")), "{client}");
            assert!(
                validators.contains(&format!("export function {name}(")),
                "{validators}"
            );
        }
    }

    #[test]
    fn empty_media_tags_get_client_call_aliases() {
        let media = ["---", "..."];
        let names = response_media_names("validateReadthingResponse200", &media);
        assert_eq!(names[0].name, "validateReadthingResponse200Media");
        assert_eq!(names[1].name, "validateReadthingResponse200Media2");
        assert_eq!(names[1].collision, Some(media[0]));
    }

    #[test]
    fn response_validation_covers_a_two_xx_range_and_an_exact_error_branch() {
        // A 2XX range branch is a success, so it validates result.data; an exact non-2xx branch is a
        // documented error, so it validates result.error.
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/poll": {
                    "get": {
                        "operationId": "pollthing",
                        "responses": {
                            "2XX": { "description": "range success", "content": { "application/json": { "schema": { "type": "object", "properties": { "value": { "type": "string" } } } } } },
                            "500": { "description": "server error", "content": { "application/json": { "schema": { "type": "object", "properties": { "code": { "type": "integer" } } } } } }
                        }
                    }
                }
            }
        });
        let content = emit_validated_operation(document, "pollthing", false, true);
        assert!(
            content.contains(
                r#"    if (result.outcome === 500) {
      validatePollthingResponse500(result.error, [], responseIssues);
    } else if (result.outcome === "2XX") {
      validatePollthingResponse2XX(result.data, [], responseIssues);
    }"#
            ),
            "response block mismatch:\n{content}"
        );
    }

    // --- typed response headers ------------------------------------------------------------

    fn headered_operation_document() -> Value {
        json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/things": {
                    "get": {
                        "operationId": "fetchThing",
                        "responses": {
                            "200": {
                                "description": "ok",
                                "headers": {
                                    "X-Token": { "required": true, "schema": { "type": "string" } }
                                },
                                "content": { "application/json": { "schema": { "type": "string" } } }
                            },
                            "404": {
                                "description": "missing",
                                "content": { "application/json": { "schema": { "type": "string" } } }
                            }
                        }
                    }
                }
            }
        })
    }

    #[test]
    fn headered_response_arm_narrows_meta_headers() {
        let (content, diagnostics) = emit_operation(headered_operation_document(), "fetchthing");
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert!(
            content.contains(
                "import type { FetchThingResponse200, FetchThingResponse200Headers, FetchThingResponse404 } from \"../../types/operations/fetchthing.js\";"
            ),
            "operation type import must carry the headers interface name:\n{content}"
        );
        assert!(
            content.contains("import type { TypedHeaders } from \"../../types/headers.js\";"),
            "TypedHeaders must be imported when a response declares headers:\n{content}"
        );
        assert!(
            content.contains(
                "| { outcome: 200; ok: true; status: 200; data: FetchThingResponse200; meta: ResponseMeta & { readonly headers: TypedHeaders<keyof FetchThingResponse200Headers & string> } }"
            ),
            "the headered arm must narrow meta to the intersection type:\n{content}"
        );
        assert!(
            content.contains(
                "| { outcome: 404; ok: false; status: 404; error: FetchThingResponse404; meta: ResponseMeta }"
            ),
            "a sibling header-less arm must keep the plain meta type:\n{content}"
        );
    }

    #[test]
    fn headerless_client_output_unchanged() {
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "test", "version": "1" },
            "paths": {
                "/items": {
                    "get": {
                        "operationId": "listItems",
                        "responses": {
                            "200": {
                                "description": "OK",
                                "content": { "application/json": { "schema": { "type": "string" } } }
                            }
                        }
                    }
                }
            }
        });
        let expected = format!(
            "{HEADER}import type {{ ListItemsResponse200 }} from \"../../types/operations/listitems.js\";\nimport type {{ RequestPhaseFailure, ResponseMeta, ResponsePhaseFailure, UnknownHttpError }} from \"../../runtime/result.js\";\nimport {{ execute, executeOrThrow, type CallOptions, type OperationDescriptor, type Transport }} from \"../../runtime/transport.js\";\n\n// Source: workspace/openapi.json#/paths/~1items/get\nexport type ListItemsInput = {{}};\n\n// Source: workspace/openapi.json#/paths/~1items/get\nexport type ListItemsResult =\n  | {{ outcome: 200; ok: true; status: 200; data: ListItemsResponse200; meta: ResponseMeta }}\n  | {{ outcome: \"unmatched\"; ok: false; status: number; error: UnknownHttpError; meta: ResponseMeta }}\n  | ResponsePhaseFailure<200>\n  | RequestPhaseFailure;\n\nexport type ListItemsCallArgs<_S extends string> = [options?: CallOptions];\n\n// Source: workspace/openapi.json#/paths/~1items/get\nconst descriptor: OperationDescriptor = {{\n  operationId: \"listItems\",\n  method: \"GET\",\n  path: [\n    [{{ kind: \"literal\", text: \"/\" }}, {{ kind: \"literal\", text: \"items\" }}],\n  ],\n  params: [],\n  body: null,\n  accept: \"application/json\",\n  credentialHeaders: [\"authorization\"],\n  security: null,\n  responses: [\n    {{ match: \"200\", kind: \"exact\", status: 200, bodyless: false, media: [[\"application/json\", \"json\"]], hasContentTypeDiscriminant: false }},\n  ],\n  baseUrl: {{ kind: \"literal\", value: \"https://api.example.test/v1\" }},\n  fetchDefaults: {{}},\n}};\n\n// Source: workspace/openapi.json#/paths/~1items/get\n/**\n * @remarks\n * Successful response data is decoded but unchecked against the OpenAPI schema.\n * \n * @returns A typed result covering every documented response and failure.\n */\nexport async function listItems<S extends string = never>(transport: Transport<S>, input: ListItemsInput, ...args: ListItemsCallArgs<S>): Promise<ListItemsResult> {{\n  return execute<ListItemsResult>(transport, descriptor, input, args[0]);\n}}\n\n// Source: workspace/openapi.json#/paths/~1items/get\n/**\n * @remarks\n * Successful response data is decoded but unchecked against the OpenAPI schema.\n * \n * @returns The successful response data and its response metadata.\n */\nexport async function listItemsOrThrow<S extends string = never>(transport: Transport<S>, input: ListItemsInput, ...args: ListItemsCallArgs<S>): Promise<{{ data: ListItemsResponse200; meta: ResponseMeta }}> {{\n  return executeOrThrow<ListItemsResult>(transport, descriptor, input, args[0]);\n}}\n"
        );
        let (actual, diagnostics) = emit_operation(document, "listitems");
        assert_eq!(
            actual, expected,
            "a header-less document's client output must stay byte-identical to before response-header narrowing existed"
        );
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    }

    #[test]
    fn response_validation_binds_header_validator() {
        // 200 carries both a validated JSON body and a header; 204 carries only a header, with no
        // payload to validate at all — the header check must still bind on its own.
        let document = json!({
            "openapi": "3.1.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/things": {
                    "get": {
                        "operationId": "fetchThing",
                        "responses": {
                            "200": {
                                "description": "ok",
                                "headers": {
                                    "X-Token": { "required": true, "schema": { "type": "string" } }
                                },
                                "content": {
                                    "application/json": {
                                        "schema": { "type": "object", "properties": { "id": { "type": "string" } } }
                                    }
                                }
                            },
                            "204": {
                                "description": "no content",
                                "headers": {
                                    "X-Trace": { "schema": { "type": "string" } }
                                }
                            }
                        }
                    }
                }
            }
        });
        let enabled = emit_validated_operation(document.clone(), "fetchthing", false, true);
        assert!(
            enabled.contains(
                r#"    if (result.outcome === 200) {
      validateFetchThingResponse200(result.data, [], responseIssues);
      validateFetchThingResponse200Headers(result.meta.headers, [], responseIssues);
    } else if (result.outcome === 204) {
      validateFetchThingResponse204Headers(result.meta.headers, [], responseIssues);
    }"#
            ),
            "response block mismatch:\n{enabled}"
        );
        assert!(
            enabled.contains(
                "import { validateFetchThingResponse200, validateFetchThingResponse200Headers, validateFetchThingResponse204Headers } from \"../../validators/operations/fetchthing.js\";"
            ),
            "{enabled}"
        );

        // The resolved config rejects a generated engine with both directions off, so request
        // validation stays on here — only the response direction (and with it, header binding)
        // is what this assertion cares about.
        let disabled = emit_validated_operation(document, "fetchthing", true, false);
        // The meta narrowing itself is unconditional (a types concern), but with response
        // validation off there is no responseIssues buffer and no validator call at all.
        assert!(
            disabled.contains(
                "meta: ResponseMeta & { readonly headers: TypedHeaders<keyof FetchThingResponse200Headers & string> } }"
            ),
            "{disabled}"
        );
        assert!(
            !disabled.contains("validateFetchThingResponse200Headers("),
            "response validation disabled must not call the header validator:\n{disabled}"
        );
        assert!(
            !disabled.contains("validateFetchThingResponse204Headers("),
            "{disabled}"
        );
        assert!(!disabled.contains("responseIssues"), "{disabled}");
    }

    // --- streaming responses and request bodies --------------------------------------------------

    /// One `GET` whose 200 declares exactly `media`, so the plan carries a single streaming entry.
    fn single_media_stream_document(operation_id: &str, path: &str, media: Value) -> Value {
        json!({
            "openapi": "3.1.0",
            "paths": {
                path: {
                    "get": {
                        "operationId": operation_id,
                        "responses": {
                            "200": { "description": "streamed", "content": media }
                        }
                    }
                }
            }
        })
    }

    #[test]
    fn only_a_client_that_sends_events_carries_the_frame_encoder() {
        // The encoder is the caller's half of a streaming request body: the input is a byte stream,
        // and this is what turns typed events into one. A client that only *reads* streams has
        // nothing to frame, so it must not carry it.
        let sending = json!({
            "openapi": "3.1.0",
            "paths": {
                "/publish": {
                    "post": {
                        "operationId": "publishTicks",
                        "requestBody": {
                            "required": true,
                            "content": {
                                "application/json": { "schema": { "type": "object" } },
                                "text/event-stream": { "schema": { "type": "object" } }
                            }
                        },
                        "responses": { "204": { "description": "accepted" } }
                    }
                }
            }
        });
        let (files, diagnostics) = emit_all_client_files(&sending);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let serialize = runtime_file(&files, "serialize.ts");
        assert!(
            serialize.contains("export function encodeSseEvents<TData>("),
            "an operation that can send events carries the encoder: {serialize}"
        );

        let (reading, reading_diagnostics) = emit_all_client_files(&single_media_stream_document(
            "watchTicks",
            "/ticks",
            json!({ "text/event-stream": { "schema": { "type": "string" } } }),
        ));
        assert!(reading_diagnostics.is_empty(), "{reading_diagnostics:#?}");
        assert!(
            !runtime_file(&reading, "serialize.ts").contains("encodeSseEvents"),
            "a read-only streaming client frames nothing and carries no encoder"
        );
    }

    #[test]
    fn an_sse_operation_drags_in_the_raw_region_it_is_built_on_without_naming_its_reader() {
        let (sse_files, diagnostics) = emit_all_client_files(&single_media_stream_document(
            "watchTicks",
            "/ticks",
            json!({ "text/event-stream": { "schema": { "type": "string" } } }),
        ));
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        // `sse-decode` is written against helpers that live in `stream-raw`, so selecting the event
        // decoder has to select the raw region too or the emitted runtime does not compile.
        let serialize = runtime_file(&sse_files, "serialize.ts");
        assert!(
            serialize.contains("export function decodeSseStream("),
            "{serialize}"
        );
        assert!(
            serialize.contains("export function readRawStream("),
            "{serialize}"
        );
        // The module itself names only the decoder it calls: the raw reader is a region dependency,
        // not an import, and importing it would leave an unused binding.
        let operation = &sse_files
            .iter()
            .find(|file| file.relative_path == "client/operations/watchticks.ts")
            .expect("operation module")
            .content;
        assert!(
            operation.contains("import { decodeSseStream } from \"../../runtime/serialize.js\";"),
            "{operation}"
        );

        let (raw_files, diagnostics) = emit_all_client_files(&single_media_stream_document(
            "downloadBlob",
            "/blob",
            json!({ "application/octet-stream": { "x-oasts-streaming": true } }),
        ));
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        // A raw-only operation must not link the event parser it never runs.
        let serialize = runtime_file(&raw_files, "serialize.ts");
        assert!(
            serialize.contains("export function readRawStream("),
            "{serialize}"
        );
        assert!(
            !serialize.contains("export function decodeSseStream("),
            "{serialize}"
        );
        let operation = &raw_files
            .iter()
            .find(|file| file.relative_path == "client/operations/downloadblob.ts")
            .expect("operation module")
            .content;
        assert!(
            operation.contains("import { readRawStream } from \"../../runtime/serialize.js\";"),
            "{operation}"
        );
    }

    #[test]
    fn only_a_branch_rendering_its_payload_inline_imports_sseevent_and_ships_a_stream_decoder() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/report": {
                    "get": {
                        "operationId": "readReport",
                        "responses": {
                            "200": {
                                "description": "either family",
                                "content": {
                                    "text/event-stream": { "schema": { "type": "string" } },
                                    "application/octet-stream": { "x-oasts-streaming": true }
                                }
                            }
                        }
                    }
                },
                "/ticks": {
                    "get": {
                        "operationId": "watchTicks",
                        "responses": {
                            "200": {
                                "description": "one entry, so the status-wide alias carries it",
                                "content": {
                                    "text/event-stream": { "schema": { "type": "string" } }
                                }
                            }
                        }
                    }
                }
            }
        });
        let (files, diagnostics) = emit_all_client_files(&document);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");

        let discriminated = &files
            .iter()
            .find(|file| file.relative_path == "client/operations/readreport.ts")
            .expect("operation module")
            .content;
        // Two entries on one status discriminate on content type, so this module renders each arm's
        // payload itself — and only then does it write the word `SseEvent`.
        assert!(
            discriminated.contains(
                "import type { RequestPhaseFailure, ResponseMeta, ResponsePhaseFailure, SseEvent, UnknownHttpError } from \"../../runtime/result.js\";"
            ),
            "{discriminated}"
        );
        assert!(
            discriminated.contains(
                "data: AsyncIterable<SseEvent<string>>; contentType: \"text/event-stream\""
            ),
            "{discriminated}"
        );
        assert!(
            discriminated.contains(
                "data: ReadableStream<Uint8Array>; contentType: \"application/octet-stream\""
            ),
            "{discriminated}"
        );
        // Each family ships its own reader through the descriptor, so the transport never names
        // either one and an operation links only what it declares.
        assert!(
            discriminated.contains(
                "media: [[\"text/event-stream\", { sse: decodeSseStream, onEvent: null }], [\"application/octet-stream\", { raw: readRawStream }]]"
            ),
            "{discriminated}"
        );

        let alias_path = &files
            .iter()
            .find(|file| file.relative_path == "client/operations/watchticks.ts")
            .expect("operation module")
            .content;
        // The alias-path branch names its payload through the types artifact, which imports its own
        // copy of `SseEvent`. Importing it here too would be an unused binding, which is a hard
        // failure under a consumer's `noUnusedLocals`.
        assert!(!alias_path.contains("SseEvent"), "{alias_path}");
    }

    /// One SSE-only branch whose events convert, one whose schema reaches no representation, and one
    /// status pairing a converting buffered entry with a converting event stream.
    fn converting_event_document() -> Value {
        json!({
            "openapi": "3.1.0",
            "info": { "title": "T", "version": "1.0.0" },
            "paths": {
                "/ticks": {
                    "get": {
                        "operationId": "watchTicks",
                        "responses": {
                            "200": {
                                "description": "one entry, so no contentType discriminant",
                                "content": {
                                    "text/event-stream": { "schema": { "$ref": "#/components/schemas/Event" } }
                                }
                            }
                        }
                    }
                },
                "/plain": {
                    "get": {
                        "operationId": "watchPlain",
                        "responses": {
                            "200": {
                                "description": "nothing here reaches a representation",
                                "content": { "text/event-stream": { "schema": { "type": "string" } } }
                            }
                        }
                    }
                },
                "/report": {
                    "get": {
                        "operationId": "readReport",
                        "responses": {
                            "200": {
                                "description": "a buffered entry beside an event stream",
                                "content": {
                                    "application/json": { "schema": { "$ref": "#/components/schemas/Event" } },
                                    "text/event-stream": { "schema": { "$ref": "#/components/schemas/Event" } }
                                }
                            }
                        }
                    }
                }
            },
            "components": {
                "schemas": {
                    "Event": {
                        "type": "object",
                        "required": ["at"],
                        "properties": { "at": { "type": "string", "format": "date-time" } }
                    }
                }
            }
        })
    }

    fn operation_module(files: &[GeneratedFile], base: &str) -> String {
        files
            .iter()
            .find(|file| file.relative_path == format!("client/operations/{base}.ts"))
            .expect("operation module")
            .content
            .clone()
    }

    #[test]
    fn a_converting_event_stream_binds_its_codec_to_the_descriptor_hook() {
        let (files, diagnostics) = emit_transforming_files(converting_event_document(), false);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");

        let alias_path = operation_module(&files, "watchticks");
        // The pair is the event's, not the payload's: the payload is the stream around it, which is
        // the same declaration on both surfaces because the runtime converts before it yields.
        assert!(
            alias_path.contains("export type WatchTicksResponse200Event = Event;"),
            "{alias_path}"
        );
        assert!(
            alias_path.contains("export type WatchTicksResponse200EventWire = EventWire;"),
            "{alias_path}"
        );
        assert!(
            alias_path.contains(
                "function checkWatchTicksResponse200Event(data: WatchTicksResponse200EventWire): unknown {\n  return decodeWatchTicksResponse200Event(data);\n}\n"
            ),
            "{alias_path}"
        );
        assert!(
            alias_path
                .contains("{ sse: decodeSseStream, onEvent: checkWatchTicksResponse200Event }"),
            "{alias_path}"
        );
        // Nothing converts after the call, so no pre-conversion result surface is declared and the
        // function still hands the kernel its own result type.
        assert!(!alias_path.contains("WatchTicksResultWire"), "{alias_path}");
        assert!(
            alias_path.contains(
                "  return execute<WatchTicksResult>(transport, descriptor, input, args[0]);\n"
            ),
            "{alias_path}"
        );

        // A schema no representation reaches declares no pair and binds no hook.
        let plain = operation_module(&files, "watchplain");
        assert!(plain.contains("onEvent: null }"), "{plain}");
        assert!(!plain.contains("WatchPlainResponse200Event"), "{plain}");

        // On a discriminated status the two entries convert through different mechanisms: the
        // buffered arm after the call, the event arm inside the runtime.
        let inline = operation_module(&files, "readreport");
        assert!(
            inline.contains(
                "data: AsyncIterable<SseEvent<Event>>; contentType: \"text/event-stream\""
            ),
            "{inline}"
        );
        assert!(
            inline.contains(
                "      return { ...result, data: decodeReadReportResponse200ApplicationJson(result.data) };\n"
            ),
            "{inline}"
        );
        assert!(
            inline.contains(
                "onEvent: checkReadReportResponse200TextEventStreamEvent }]], hasContentTypeDiscriminant: true }"
            ),
            "{inline}"
        );
        // The event arm is the one payload the two result surfaces agree on.
        assert!(
            inline.contains(
                "data: ReadReportResponse200ApplicationJsonWire; contentType: \"application/json\""
            ),
            "{inline}"
        );
    }

    #[test]
    fn a_per_event_pipeline_validates_before_it_converts() {
        // The two halves are independent switches, and the order they compose in is contractual: a
        // validator describes the wire value, so it runs before the codec replaces it.
        let (files, _) = emit_transforming_files(converting_event_document(), true);
        let content = operation_module(&files, "watchticks");
        assert!(
            content.contains(
                "function checkWatchTicksResponse200Event(data: WatchTicksResponse200EventWire): unknown {\n  const eventIssues: Issue[] = [];\n  validateWatchTicksResponse200(data, [], eventIssues);\n  if (eventIssues.length > 0) {\n    throw eventIssues;\n  }\n  return decodeWatchTicksResponse200Event(data);\n}\n"
            ),
            "{content}"
        );
        // Validation alone still returns the checked value unchanged.
        let plain = operation_module(&files, "watchplain");
        assert!(
            plain.contains(
                "function checkWatchPlainResponse200Event(data: unknown): unknown {\n  const eventIssues: Issue[] = [];\n  validateWatchPlainResponse200(data, [], eventIssues);\n  if (eventIssues.length > 0) {\n    throw eventIssues;\n  }\n  return data;\n}\n"
            ),
            "{plain}"
        );
    }

    #[test]
    fn a_streaming_success_branch_documents_that_ok_true_precedes_any_body_byte() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/ticks": {
                    "get": {
                        "operationId": "watchTicks",
                        "responses": {
                            "200": {
                                "description": "streamed",
                                "content": {
                                    "text/event-stream": { "schema": { "type": "string" } }
                                }
                            }
                        }
                    }
                },
                "/count": {
                    "get": {
                        "operationId": "countTicks",
                        "responses": {
                            "200": {
                                "description": "buffered",
                                "content": {
                                    "application/json": { "schema": { "type": "integer" } }
                                }
                            }
                        }
                    }
                }
            }
        });
        let (files, diagnostics) = emit_all_client_files(&document);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        const REMARK: &str = "A streaming branch resolves when the response headers arrive, so `ok: true` attests only the matched status";

        let streaming = &files
            .iter()
            .find(|file| file.relative_path == "client/operations/watchticks.ts")
            .expect("operation module")
            .content;
        // Both call variants carry it: the weaker proof is a property of the result, not of which
        // entry point produced it.
        assert_eq!(streaming.matches(REMARK).count(), 2, "{streaming}");

        let buffered = &files
            .iter()
            .find(|file| file.relative_path == "client/operations/countticks.ts")
            .expect("operation module")
            .content;
        assert!(!buffered.contains(REMARK), "{buffered}");
    }

    #[test]
    fn a_streaming_remark_names_the_unit_each_branch_streams() {
        const HEAD: &str = "A streaming branch resolves when the response headers arrive, so `ok: true` attests only the matched status, the selected media type, and that the stream handle was created.";
        let events = json!({ "text/event-stream": { "itemSchema": { "type": "object", "properties": { "data": { "type": "string" } } } } });
        let items = json!({ "application/jsonl": { "itemSchema": { "type": "integer" } } });
        let records = json!({ "application/json-seq": { "itemSchema": { "type": "integer" } } });
        for (version, responses, sentence) in [
            (
                "3.1.0",
                json!({ "200": { "description": "events", "content": { "text/event-stream": { "schema": { "type": "integer" } } } } }),
                "Each server-sent event proves its own framing and decoding as it is yielded, and carries the wire form of its schema; a raw byte stream is never checked against a schema at all.",
            ),
            (
                "3.2.0",
                json!({ "200": { "description": "events", "content": events.clone() } }),
                "Each server-sent event proves its own framing and decoding as it is yielded; a raw byte stream is never checked against a schema at all.",
            ),
            (
                "3.2.0",
                json!({ "200": { "description": "items", "content": items.clone() } }),
                "Each sequence item proves its own framing and decoding as it is yielded; a raw byte stream is never checked against a schema at all.",
            ),
            (
                "3.2.0",
                json!({ "200": { "description": "records", "content": records.clone() } }),
                "Each sequence item proves its own framing and decoding as it is yielded; a raw byte stream is never checked against a schema at all.",
            ),
            (
                "3.2.0",
                json!({
                    "200": { "description": "events", "content": events.clone() },
                    "201": { "description": "items", "content": items.clone() }
                }),
                "Each server-sent event and each sequence item proves its own framing and decoding as it is yielded; a raw byte stream is never checked against a schema at all.",
            ),
        ] {
            let document = json!({
                "openapi": version,
                "info": { "title": "t", "version": "1" },
                "paths": { "/ticks": { "get": { "operationId": "watchTicks", "responses": responses.clone() } } }
            });
            let (files, diagnostics) = emit_all_client_files(&document);
            assert!(diagnostics.is_empty(), "{diagnostics:#?}");
            let module = operation_module(&files, "watchticks");
            let remark = format!(" * @remarks\n * {HEAD} {sentence}\n");
            assert_eq!(
                module.matches(&remark).count(),
                2,
                "{version} {responses}: {module}"
            );
        }
    }

    #[test]
    fn a_streaming_request_body_is_bytes_on_the_input_and_ships_the_stream_encoder() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/upload": {
                    "post": {
                        "operationId": "uploadBlob",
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
        let (content, diagnostics) = emit_operation(document, "uploadblob");
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert!(
            content.contains("  body: ReadableStream<Uint8Array>;"),
            "{content}"
        );
        // The encoder travels in the descriptor rather than as a `kind` tag, so a client that sends
        // no stream never links `streamBody`.
        assert!(
            content.contains("body: streamBody(\"application/octet-stream\"),"),
            "{content}"
        );
        assert!(content.contains("streamBody,"), "{content}");
    }

    #[test]
    fn a_statically_bodyless_branch_drops_its_streaming_media_and_keeps_its_buffered_entries() {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {
                "/probe": {
                    "head": {
                        "operationId": "probeTicks",
                        "responses": {
                            "200": {
                                "description": "HEAD fixes the body to null",
                                "content": {
                                    "text/event-stream": { "schema": { "type": "string" } }
                                }
                            }
                        }
                    }
                },
                "/drain": {
                    "get": {
                        "operationId": "drainTicks",
                        "responses": {
                            "204": {
                                "description": "an exact bodyless status cannot carry a stream",
                                "content": {
                                    "application/json": { "schema": { "type": "integer" } },
                                    "text/event-stream": { "schema": { "type": "string" } }
                                }
                            }
                        }
                    }
                }
            }
        });
        let (files, diagnostics) = emit_all_client_files(&document);
        assert_eq!(
            diagnostics
                .iter()
                .map(|diagnostic| diagnostic.code)
                .collect::<Vec<&str>>(),
            ["OASTS5204", "OASTS5204", "OASTS5204"],
            "{diagnostics:#?}"
        );

        // A `HEAD` branch never creates a handle, so naming a reader for one would be a promise the
        // runtime cannot keep.
        let head = &files
            .iter()
            .find(|file| file.relative_path == "client/operations/probeticks.ts")
            .expect("operation module")
            .content;
        assert!(
            head.contains("bodyless: true, media: [], hasContentTypeDiscriminant:"),
            "{head}"
        );

        // The buffered entry beside it is untouched: no non-streaming descriptor moves a byte.
        let drain = &files
            .iter()
            .find(|file| file.relative_path == "client/operations/drainticks.ts")
            .expect("operation module")
            .content;
        assert!(
            drain.contains("bodyless: true, media: [[\"application/json\", \"json\"]],"),
            "{drain}"
        );

        // Neither branch streams, so neither drags the stream regions into the runtime.
        let serialize = runtime_file(&files, "serialize.ts");
        assert!(
            !serialize.contains("export function decodeSseStream("),
            "{serialize}"
        );
        assert!(
            !serialize.contains("export function readRawStream("),
            "{serialize}"
        );
    }

    /// One OpenAPI 3.2 operation per querystring media class: a required form-urlencoded value with an `encoding` entry, an optional JSON value over a component, a required text value, a required text value whose schema also admits null, and an optional caller-serialized value over the same component.
    fn querystring_client_document() -> Value {
        let querystring = |name: &str, required: bool, media: Value| json!({ "name": name, "in": "querystring", "required": required, "content": media });
        let operation = |id: &str, parameter: Value| {
            json!({
                "get": {
                    "operationId": id,
                    "parameters": [parameter],
                    "responses": { "204": { "description": "ok" } }
                }
            })
        };
        let mut form = querystring(
            "terms",
            true,
            json!({
                "application/x-www-form-urlencoded": {
                    "schema": { "$ref": "#/components/schemas/Terms" },
                    "encoding": { "tags": { "explode": false } }
                }
            }),
        );
        form["description"] = json!("Every search term.");
        let filter = json!({ "schema": { "$ref": "#/components/schemas/Filter" } });
        json!({
            "openapi": "3.2.0",
            "info": { "title": "test", "version": "1" },
            "components": {
                "schemas": {
                    "Terms": {
                        "type": "object",
                        "required": ["term"],
                        "properties": {
                            "term": { "type": "string" },
                            "tags": { "type": "array", "items": { "type": "string" } }
                        }
                    },
                    "Filter": {
                        "type": "object",
                        "properties": { "limit": { "type": "integer" } }
                    }
                }
            },
            "paths": {
                "/form": operation("formSearch", form),
                "/json": operation(
                    "jsonSearch",
                    querystring("filter", false, json!({ "application/json": filter }))
                ),
                "/text": operation(
                    "textSearch",
                    querystring(
                        "selector",
                        true,
                        json!({ "text/plain": { "schema": { "type": "string" } } })
                    )
                ),
                "/nullable-text": operation(
                    "nullableTextSearch",
                    querystring(
                        "selector",
                        true,
                        json!({ "text/plain": { "schema": { "type": ["string", "null"] } } })
                    )
                ),
                "/raw": operation(
                    "rawSearch",
                    querystring("path", false, json!({ "application/jsonpath": filter }))
                )
            }
        })
    }

    #[test]
    fn a_component_named_like_the_null_excluding_generic_is_imported_under_an_alias() {
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "test", "version": "1" },
            "components": {
                "schemas": {
                    "NonNullable": { "type": ["string", "null"], "enum": ["a", null] }
                }
            },
            "paths": {
                "/pick": {
                    "get": {
                        "operationId": "pick",
                        "parameters": [{
                            "name": "choice",
                            "in": "querystring",
                            "required": true,
                            "content": { "text/plain": { "schema": { "$ref": "#/components/schemas/NonNullable" } } }
                        }],
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });
        let (files, _) = emit_validated_files(&document, true, false);
        let pick = operation_file(&files, "pick");
        assert!(
            pick.contains("import type { NonNullable as NonNullableBody } from \"../../types/components/nonnullable.js\";\n"),
            "{pick}"
        );
        assert_eq!(
            block(&pick, "export type PickInput = {", "\n};"),
            "export type PickInput = {\n  querystring: NonNullable<NonNullableBody>;\n};"
        );
    }

    #[test]
    fn a_component_named_like_the_null_excluding_generic_is_aliased_where_a_response_part_drops_null()
     {
        let choice = json!({ "$ref": "#/components/schemas/NonNullable" });
        let operation = |id: &str, content: Value| json!({ "get": { "operationId": id, "responses": { "200": { "description": "ok", "content": content } } } });
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "test", "version": "1" },
            "components": {
                "schemas": {
                    "NonNullable": { "type": ["string", "null"], "enum": ["a", null] }
                }
            },
            "paths": {
                "/named": operation("named", json!({ "multipart/form-data": {
                    "schema": { "type": "object", "properties": { "choice": choice } }
                } })),
                "/ordered": operation("ordered", json!({ "multipart/mixed": {
                    "schema": { "type": "array", "prefixItems": [choice], "items": false }
                } })),
                "/streamed": operation("streamed", json!({ "multipart/mixed": { "itemSchema": choice } })),
                "/nested": operation("nested", json!({ "multipart/form-data": {
                    "schema": {
                        "type": "object",
                        "properties": { "inner": { "type": "object", "properties": { "choice": choice } } }
                    },
                    "encoding": {
                        "inner": {
                            "contentType": "multipart/form-data",
                            "encoding": { "choice": { "contentType": "text/plain" } }
                        }
                    }
                } }))
            }
        });
        let (files, diagnostics) = emit_files_with_types(document, false, json!({}));
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        for (id, data) in [
            (
                "named",
                "{\n    choice?: NonNullable<NonNullableBody>;\n    [key: string]: unknown;\n  }",
            ),
            ("ordered", "[NonNullable<NonNullableBody>]"),
            ("streamed", "AsyncIterable<NonNullable<NonNullableBody>>"),
            (
                "nested",
                "{\n    inner?: {\n      choice?: NonNullable<NonNullableBody>;\n      [key: string]: unknown;\n    };\n    [key: string]: unknown;\n  }",
            ),
        ] {
            let content = operation_file(&files, id);
            assert!(
                content.contains("import type { NonNullable as NonNullableBody } from \"../../types/components/nonnullable.js\";\n"),
                "{content}"
            );
            assert_eq!(read_data_type(&content), data, "{id}");
        }
    }

    /// The text from the first line starting with `start` through the next line equal to `end`.
    fn block<'a>(content: &'a str, start: &str, end: &str) -> &'a str {
        let from = content.find(start).expect("the block's first line");
        let to = from + content[from..].find(end).expect("the block's end") + end.len();
        &content[from..to]
    }

    #[test]
    fn only_an_operation_with_a_cookie_style_parameter_lists_its_cookie_api_keys() {
        let cookie = |style: &str| json!({ "name": "rgb", "in": "cookie", "style": style, "schema": { "type": "object", "properties": { "R": { "type": "integer" } } } });
        let operation = |id: &str, parameter: Value, security: Value| {
            json!({
                "get": {
                    "operationId": id,
                    "security": security,
                    "parameters": [parameter],
                    "responses": { "204": { "description": "ok" } }
                }
            })
        };
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "test", "version": "1" },
            "components": {
                "securitySchemes": {
                    "cookieKey": { "type": "apiKey", "in": "cookie", "name": "sid" },
                    "otherKey": { "type": "apiKey", "in": "cookie", "name": "csrf" },
                    "queryKey": { "type": "apiKey", "in": "query", "name": "api_key" }
                }
            },
            "paths": {
                "/styled": operation("styled", cookie("cookie"), json!([{ "otherKey": [] }, { "cookieKey": [], "queryKey": [] }])),
                "/form": operation("form", cookie("form"), json!([{ "cookieKey": [] }])),
                "/keyless": operation("keyless", cookie("cookie"), json!([{ "queryKey": [] }]))
            }
        });
        let (files, _) = emit_validated_files(&document, true, false);
        assert!(
            operation_file(&files, "styled")
                .contains("\"],\n  credentialCookies: [\"csrf\", \"sid\"],\n  security: "),
            "{}",
            operation_file(&files, "styled")
        );
        for id in ["form", "keyless"] {
            let content = operation_file(&files, id);
            assert!(!content.contains("credentialCookies"), "{content}");
        }
    }

    #[test]
    fn a_form_querystring_with_a_wrapped_field_is_checked_field_by_field() {
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "test", "version": "1" },
            "paths": {
                "/search": {
                    "get": {
                        "operationId": "search",
                        "parameters": [{
                            "name": "terms",
                            "in": "querystring",
                            "content": {
                                "application/x-www-form-urlencoded": {
                                    "schema": {
                                        "type": "object",
                                        "required": ["term"],
                                        "properties": {
                                            "term": { "type": "string" },
                                            "note": { "type": "string" }
                                        }
                                    },
                                    "encoding": { "note": { "contentType": "text/plain, application/json" } }
                                }
                            }
                        }],
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        });
        let (files, _) = emit_validated_files(&document, true, false);
        let search = operation_file(&files, "search");
        assert!(
            search.contains("  const requestIssues: Issue[] = [];\n  if (input.querystring?.term !== undefined) {\n    validateSearchQuerystringTerm(input.querystring?.term, [\"querystring\", \"term\"], requestIssues);\n  }\n  if (input.querystring?.note?.body !== undefined) {\n    validateSearchQuerystringNote(input.querystring?.note?.body, [\"querystring\", \"note\", \"body\"], requestIssues);\n  }\n  if (requestIssues.length > 0) {\n"),
            "{search}"
        );
    }

    #[test]
    fn a_querystring_is_typed_described_and_sent_by_its_media_encoder() {
        let (files, diagnostics) = emit_validated_files(&querystring_client_document(), true, true);
        assert_eq!(
            diagnostics
                .iter()
                .map(|diagnostic| diagnostic.code)
                .collect::<Vec<_>>(),
            ["OASTS5006"]
        );

        let form = operation_file(&files, "formsearch");
        assert_eq!(
            block(&form, "export type FormSearchInput = {", "\n};"),
            "export type FormSearchInput = {\n  /**\n   * Every search term.\n   */\n  querystring: {\n    term: string;\n    tags?: string[];\n  };\n};"
        );
        assert_eq!(
            block(&form, "  params: [],", "  body: null,"),
            "  params: [],\n  querystring: { required: true, encode: urlencodedQuerystring([\n    { name: \"term\", required: true, payloads: [\"text\"] },\n    { name: \"tags\", required: false, style: \"form\", explode: false, allowReserved: false },\n  ]) },\n  body: null,"
        );
        assert!(
            form.contains("import { execute, urlencodedQuerystring, type CallOptions, type OperationDescriptor, type Transport } from \"../../runtime/transport.js\";\n"),
            "{form}"
        );
        assert!(
            form.contains(" * @param terms - Every search term.\n"),
            "{form}"
        );
        assert!(
            form.contains("  if (input.querystring !== undefined) {\n    validateFormSearchQuerystring(input.querystring, [\"querystring\"], requestIssues);\n  }\n"),
            "{form}"
        );

        let json = operation_file(&files, "jsonsearch");
        assert_eq!(
            block(&json, "export type JsonSearchInput = {", "\n};"),
            "export type JsonSearchInput = {\n  querystring?: Filter;\n};"
        );
        assert!(
            json.contains("import type { Filter } from \"../../types/components/filter.js\";\n"),
            "{json}"
        );
        assert!(
            json.contains("  params: [],\n  querystring: { required: false, encode: jsonQuerystring },\n  body: null,"),
            "{json}"
        );
        assert!(
            json.contains("import { execute, jsonQuerystring, type CallOptions"),
            "{json}"
        );
        assert!(
            json.contains("    validateJsonSearchQuerystring(input.querystring, [\"querystring\"], requestIssues);\n"),
            "{json}"
        );

        let text = operation_file(&files, "textsearch");
        assert_eq!(
            block(&text, "export type TextSearchInput = {", "\n};"),
            "export type TextSearchInput = {\n  querystring: string;\n};"
        );
        assert!(
            text.contains("  querystring: { required: true, encode: textQuerystring },\n"),
            "{text}"
        );
        assert!(
            text.contains("import { execute, textQuerystring, type CallOptions"),
            "{text}"
        );

        // A query string cannot carry a JSON null, so a text value is typed without it.
        let nullable = operation_file(&files, "nullabletextsearch");
        assert_eq!(
            block(&nullable, "export type NullableTextSearchInput = {", "\n};"),
            "export type NullableTextSearchInput = {\n  querystring: NonNullable<string | null>;\n};"
        );
        assert!(
            nullable.contains("  querystring: { required: true, encode: textQuerystring },\n"),
            "{nullable}"
        );

        // The caller's pre-serialized string is neither typed by the schema nor checked against it.
        let raw = operation_file(&files, "rawsearch");
        assert_eq!(
            block(&raw, "export type RawSearchInput = {", "\n};"),
            "export type RawSearchInput = {\n  querystring?: string;\n};"
        );
        assert!(
            raw.contains("  querystring: { required: false, encode: serializedQuerystring },\n"),
            "{raw}"
        );
        assert!(
            raw.contains(
                "import { execute, executeOrThrow, serializedQuerystring, type CallOptions"
            ),
            "{raw}"
        );
        assert!(!raw.contains("Filter"), "{raw}");
        assert!(!raw.contains("requestIssues"), "{raw}");
    }

    /// A urlencoded field whose schema admits only objects, arrays or null, which a multipart part sends as JSON, is a form field like any other: it goes through the form serializer, in a body of every version and in an OpenAPI 3.2 form querystring, and a declared `text/plain` on it is no error.
    #[test]
    fn a_urlencoded_field_admitting_only_objects_arrays_or_null_keeps_the_form_serializer() {
        let obj = || json!({ "$ref": "#/components/schemas/Obj" });
        for version in ["3.0.4", "3.1.2", "3.2.0"] {
            let maybe = if version == "3.0.4" {
                json!({ "allOf": [obj()], "nullable": true })
            } else {
                json!({ "oneOf": [obj(), { "type": "null" }] })
            };
            let form = json!({
                "type": "object",
                "properties": {
                    "both": { "anyOf": [
                        { "type": "object", "properties": { "a": { "type": "integer" } } },
                        { "type": "array", "items": { "type": "integer" } }
                    ] },
                    "maybe": maybe,
                    "maybes": { "type": "array", "items": maybe },
                    "maybeText": maybe
                }
            });
            let mut paths = json!({ "/form": { "post": {
                "operationId": "sendForm",
                "requestBody": { "required": true, "content": {
                    "application/x-www-form-urlencoded": {
                        "schema": form,
                        "encoding": { "maybeText": { "contentType": "text/plain" } }
                    }
                } },
                "responses": { "204": { "description": "ok" } }
            } } });
            if version == "3.2.0" {
                paths["/search"] = json!({ "get": {
                    "operationId": "search",
                    "parameters": [{
                        "name": "q",
                        "in": "querystring",
                        "required": true,
                        "content": { "application/x-www-form-urlencoded": { "schema": form } }
                    }],
                    "responses": { "204": { "description": "ok" } }
                } });
            }
            let document = json!({
                "openapi": version,
                "info": { "title": "t", "version": "1" },
                "paths": paths,
                "components": { "schemas": {
                    "Obj": { "type": "object", "properties": { "a": { "type": "integer" } } }
                } }
            });
            let (files, diagnostics) = emit_validation_files(&document, false, false, "off");
            assert!(diagnostics.is_empty(), "{version}: {diagnostics:#?}");
            let fields = "    { name: \"both\", required: false, payloads: [\"text\"] },\n    { name: \"maybe\", required: false, payloads: [\"text\"] },\n    { name: \"maybes\", required: false, payloads: [\"text\"] },\n    { name: \"maybeText\", required: false, payloads: [\"text\"] },\n";
            let body = operation_file(&files, "sendform");
            assert_eq!(
                block(&body, "  body: urlencodedBody(", "  ]),"),
                format!(
                    "  body: urlencodedBody(\"application/x-www-form-urlencoded\", [\n{fields}  ]),"
                ),
                "{version}"
            );
            if version == "3.2.0" {
                let search = operation_file(&files, "search");
                assert_eq!(
                    block(&search, "  querystring: { required", "  ]) },"),
                    format!(
                        "  querystring: {{ required: true, encode: urlencodedQuerystring([\n{fields}  ]) }},"
                    )
                );
            }
        }
    }

    // --- OpenAPI 3.2 sequential media ------------------------------------------------------------

    /// One operation per OpenAPI 3.2 sequential framing, as a response and as a request body.
    fn sequential_document() -> Value {
        let tick = json!({ "$ref": "#/components/schemas/Tick" });
        let sse_json = json!({
            "type": "object",
            "properties": {
                "event": { "const": "tick" },
                "data": {
                    "type": "string",
                    "contentMediaType": "application/json",
                    "contentSchema": tick
                }
            }
        });
        let sse_text = json!({
            "type": "object",
            "required": ["data"],
            "properties": { "data": { "type": "string" } }
        });
        let get = |operation_id: &str, media: &str, content: Value| {
            json!({ "get": {
                "operationId": operation_id,
                "responses": { "200": { "description": "streamed", "content": { media: content } } }
            } })
        };
        let post = |operation_id: &str, media: &str, content: Value| {
            json!({ "post": {
                "operationId": operation_id,
                "requestBody": { "required": true, "content": { media: content } },
                "responses": { "204": { "description": "accepted" } }
            } })
        };
        json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "components": { "schemas": { "Tick": {
                "type": "object",
                "required": ["seq"],
                "properties": { "seq": { "type": "integer" } }
            } } },
            "paths": {
                "/feed": get("watchFeed", "application/jsonl", json!({ "itemSchema": tick })),
                "/notices": get("watchNotices", "application/json-seq", json!({ "itemSchema": tick })),
                "/ticks": get("watchTicks", "text/event-stream", json!({ "itemSchema": sse_json })),
                "/messages": get("watchMessages", "text/event-stream", json!({ "itemSchema": sse_text })),
                "/upload": post("uploadTicks", "application/jsonl", json!({ "itemSchema": tick })),
                "/records": post("recordTicks", "application/json-seq", json!({ "itemSchema": tick })),
                "/publish": post("publishTicks", "text/event-stream", json!({ "itemSchema": sse_json })),
                "/say": post("sayMessages", "text/event-stream", json!({ "itemSchema": sse_text }))
            }
        })
    }

    #[test]
    fn each_sequential_response_ships_the_decoder_for_its_framing_with_its_per_item_check() {
        let (files, diagnostics) = emit_validated_files(&sequential_document(), false, true);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let feed = operation_file(&files, "watchfeed");
        assert!(
            feed.contains("media: [[\"application/jsonl\", { sequence: decodeJsonSequence, framing: \"json-lines\", onItem: checkWatchFeedResponse200Item }]]"),
            "{feed}"
        );
        assert!(
            feed.contains("import { decodeJsonSequence } from \"../../runtime/serialize.js\";"),
            "{feed}"
        );
        assert!(
            feed.contains("function checkWatchFeedResponse200Item(data: unknown): unknown {\n  const eventIssues: Issue[] = [];\n  validateWatchFeedResponse200(data, [], eventIssues);"),
            "{feed}"
        );
        let notices = operation_file(&files, "watchnotices");
        assert!(
            notices.contains("media: [[\"application/json-seq\", { sequence: decodeJsonSequence, framing: \"json-seq\", onItem: checkWatchNoticesResponse200Item }]]"),
            "{notices}"
        );
        let messages = operation_file(&files, "watchmessages");
        assert!(
            messages.contains("media: [[\"text/event-stream\", { sse: decodeSseStream, onEvent: checkWatchMessagesResponse200Event, data: \"text\" }]]"),
            "{messages}"
        );
        // A JSON-data event is checked twice: its envelope as framed, then its decoded data.
        let ticks = operation_file(&files, "watchticks");
        assert!(
            ticks.contains("media: [[\"text/event-stream\", { sse: decodeSseStream, onEvent: checkWatchTicksResponse200Event, onFrame: checkWatchTicksResponse200Frame }]]"),
            "{ticks}"
        );
        assert!(
            ticks.contains(
                "function checkWatchTicksResponse200Frame(event: unknown): void {\n  const frameIssues: Issue[] = [];\n  validateWatchTicksResponse200Envelope(event, [], frameIssues);\n  if (frameIssues.length > 0) {\n    throw frameIssues;\n  }\n}\n"
            ),
            "{ticks}"
        );
        assert!(
            ticks.contains("import { validateWatchTicksResponse200, validateWatchTicksResponse200Envelope } from \"../../validators/operations/watchticks.js\";"),
            "{ticks}"
        );
        let serialize = runtime_file(&files, "serialize.ts");
        for export in [
            "export function decodeJsonSequence(",
            "export function readRawStream(",
            "export function decodeSseStream(",
        ] {
            assert!(serialize.contains(export), "{export}");
        }
    }

    /// One OpenAPI 3.2 text-data event stream response per item schema: operation `watch{index}` streams `items[index]`.
    fn event_id_document(items: &[Value]) -> Value {
        let paths = items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                (
                    format!("/events/{index}"),
                    json!({ "get": {
                        "operationId": format!("watch{index}"),
                        "responses": { "200": { "description": "streamed", "content": {
                            "text/event-stream": { "itemSchema": item }
                        } } }
                    } }),
                )
            })
            .collect::<serde_json::Map<_, _>>();
        json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "components": { "schemas": {
                "Event": {
                    "type": "object",
                    "required": ["data"],
                    "properties": { "data": { "type": "string" }, "id": { "type": "integer" } }
                },
                "Chain": { "anyOf": [
                    { "properties": { "id": { "type": "integer" } } },
                    { "$ref": "#/components/schemas/Chain" }
                ] }
            } },
            "paths": paths
        })
    }

    #[test]
    fn a_text_data_event_decodes_the_id_its_item_schema_types_before_its_pipeline() {
        let string_id =
            |id: Value| json!({ "properties": { "data": { "type": "string" }, "id": id } });
        let rows = [
            (string_id(json!({ "type": "integer" })), Some("\"number\"")),
            // A typeless object schema, a `$ref`, and an `allOf` adding a keyword to a referenced `id`, read the same way.
            (
                json!({ "properties": { "id": { "type": "integer" } } }),
                Some("\"number\""),
            ),
            (
                json!({ "$ref": "#/components/schemas/Event" }),
                Some("\"number\""),
            ),
            (
                json!({ "allOf": [
                    { "$ref": "#/components/schemas/Event" },
                    { "properties": { "id": { "minimum": 0 } } }
                ] }),
                Some("\"number\""),
            ),
            (
                json!({ "oneOf": [
                    { "properties": { "id": { "type": "integer" } } },
                    { "properties": { "id": { "type": "boolean" } } }
                ] }),
                Some("\"number|boolean\""),
            ),
            // A branch declaring no `id` admits any text, so the id stays the field text.
            (
                json!({ "oneOf": [
                    { "properties": { "id": { "type": "integer" } } },
                    { "properties": { "data": { "type": "string" } } }
                ] }),
                None,
            ),
            (string_id(json!({ "type": "string" })), None),
            (
                string_id(json!({ "anyOf": [{ "type": "integer" }, { "type": "string" }] })),
                None,
            ),
            (
                string_id(json!({ "anyOf": [{ "type": "integer" }, { "enum": ["5", "auto"] }] })),
                Some("\"number|string\", [\"5\"]"),
            ),
            (
                json!({ "properties": { "data": { "type": "string" } } }),
                None,
            ),
            (
                string_id(json!({ "type": "integer", "format": "int64" })),
                Some("\"number\""),
            ),
            // One `allOf` branch declaring the `id` decides it, and none leaves it the field text.
            (
                json!({ "allOf": [
                    { "$ref": "#/components/schemas/Event" },
                    { "required": ["data"] }
                ] }),
                Some("\"number\""),
            ),
            (
                json!({ "allOf": [{ "required": ["data"] }, { "properties": { "data": { "type": "string" } } }] }),
                None,
            ),
            // A branch admitting no object, or one that only reaches its own schema again, declares no `id`.
            (
                json!({ "anyOf": [{ "properties": { "id": { "type": "integer" } } }, { "type": "null" }] }),
                None,
            ),
            (json!({ "$ref": "#/components/schemas/Chain" }), None),
        ];
        let items = rows
            .iter()
            .map(|(item, _)| item.clone())
            .collect::<Vec<_>>();
        let (files, diagnostics) =
            emit_files_with_types(event_id_document(&items), false, json!({}));
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        for (index, (_, decoded)) in rows.iter().enumerate() {
            let operation = operation_file(&files, &format!("watch{index}"));
            let (on_event, import) = match decoded {
                Some(arguments) => (
                    format!("decodeSseEventId(null, {arguments})"),
                    "import { decodeSseEventId, decodeSseStream } from",
                ),
                None => ("null".to_owned(), "import { decodeSseStream } from"),
            };
            assert!(
                operation.contains(&format!(
                    "media: [[\"text/event-stream\", {{ sse: decodeSseStream, onEvent: {on_event}, data: \"text\" }}]]"
                )),
                "row {index}: {operation}"
            );
            assert!(operation.contains(import), "row {index}: {operation}");
        }
    }

    #[test]
    fn a_text_data_event_decodes_an_int64_id_by_its_digits_under_the_bigint_representation() {
        let int64 = json!({ "type": "integer", "format": "int64" });
        let (files, diagnostics) = emit_files_with_types(
            event_id_document(&[
                json!({ "properties": { "data": { "type": "string" }, "id": int64 } }),
                json!({ "properties": { "id": { "anyOf": [int64, { "type": "boolean" }] } } }),
            ]),
            false,
            json!({ "integer": "bigint" }),
        );
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        for (index, kind) in [(0, "int64"), (1, "int64|boolean")] {
            let operation = operation_file(&files, &format!("watch{index}"));
            assert!(
                operation.contains(&format!(
                    "onEvent: decodeSseEventId(checkWatch{index}Response200Event, \"{kind}\"), data: \"text\""
                )),
                "{operation}"
            );
        }
    }

    #[test]
    fn an_unvalidated_json_data_event_stream_binds_no_envelope_check() {
        let (files, diagnostics) = emit_all_client_files(&sequential_document());
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let ticks = operation_file(&files, "watchticks");
        assert!(
            ticks.contains(
                "media: [[\"text/event-stream\", { sse: decodeSseStream, onEvent: null }]]"
            ),
            "{ticks}"
        );
        assert!(!ticks.contains("Frame"), "{ticks}");
        let feed = operation_file(&files, "watchfeed");
        assert!(
            feed.contains(
                "{ sequence: decodeJsonSequence, framing: \"json-lines\", onItem: null }"
            ),
            "{feed}"
        );
    }

    #[test]
    fn a_sequential_request_body_takes_iterable_items_framed_by_the_encoder_for_its_framing() {
        let (files, diagnostics) = emit_all_client_files(&sequential_document());
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let cases = [
            ("uploadticks", "application/jsonl", "encodeJsonLines"),
            ("recordticks", "application/json-seq", "encodeJsonSeq"),
            ("publishticks", "text/event-stream", "encodeSseEvents"),
            ("saymessages", "text/event-stream", "encodeSseTextEvents"),
        ];
        for (file, media, encoder) in cases {
            let operation = operation_file(&files, file);
            assert!(
                operation.contains(&format!("  body: iterableBody(\"{media}\", {encoder}),\n")),
                "{operation}"
            );
            assert!(
                operation.contains(&format!(
                    "import {{ {encoder} }} from \"../../runtime/serialize.js\";"
                )),
                "{operation}"
            );
            assert!(
                operation.contains("import { execute, executeOrThrow, iterableBody, type CallOptions, type OperationDescriptor, type Transport } from \"../../runtime/transport.js\";"),
                "{operation}"
            );
        }
        let upload = operation_file(&files, "uploadticks");
        assert!(
            upload.contains(
                "  body: ReadableStream<Uint8Array> | AsyncIterable<Tick> | Iterable<Tick>;\n"
            ),
            "{upload}"
        );
        // Only the event items name `SseEvent`, and only those modules import it.
        let publish = operation_file(&files, "publishticks");
        assert!(
            publish.contains("  body: ReadableStream<Uint8Array> | AsyncIterable<SseEvent<Tick>> | Iterable<SseEvent<Tick>>;\n"),
            "{publish}"
        );
        assert!(
            publish.contains("import type { RequestPhaseFailure, ResponseMeta, ResponsePhaseFailure, SseEvent, UnknownHttpError } from"),
            "{publish}"
        );
        assert!(!upload.contains("SseEvent"), "{upload}");
        let serialize = runtime_file(&files, "serialize.ts");
        for export in [
            "export function encodeJsonLines(",
            "export function encodeJsonSeq(",
            "export function encodeSseEvents<TData>(",
            "export function encodeSseTextEvents(",
        ] {
            assert!(serialize.contains(export), "{export}");
        }
    }

    #[test]
    fn a_json_sequence_reader_links_neither_the_event_parser_nor_any_encoder() {
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "paths": { "/feed": { "get": {
                "operationId": "watchFeed",
                "responses": { "200": { "description": "streamed", "content": {
                    "application/jsonl": { "itemSchema": { "type": "string" } }
                } } }
            } } }
        });
        let (files, diagnostics) = emit_all_client_files(&document);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let serialize = runtime_file(&files, "serialize.ts");
        // The sequence decoder is written against `stream-raw`'s helpers, so that region comes along.
        assert!(
            serialize.contains("export function decodeJsonSequence("),
            "{serialize}"
        );
        assert!(serialize.contains("function saturatingAdd("), "{serialize}");
        assert!(
            !serialize.contains("export function decodeSseStream("),
            "{serialize}"
        );
        assert!(
            !serialize.contains("export function encodeJsonLines("),
            "{serialize}"
        );
    }

    #[test]
    fn a_component_named_like_the_event_type_is_aliased_where_the_client_names_that_type() {
        let mut document = sequential_document();
        document["components"]["schemas"]["SseEvent"] = json!({ "type": "object" });
        document["paths"]["/publish"]["post"]["requestBody"]["content"]["text/event-stream"]["itemSchema"]
            ["properties"]["data"]["contentSchema"] =
            json!({ "$ref": "#/components/schemas/SseEvent" });
        let (files, diagnostics) = emit_all_client_files(&document);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let publish = operation_file(&files, "publishticks");
        assert!(
            publish.contains(
                "import type { SseEvent as SseEventBody } from \"../../types/components/sseevent.js\";"
            ),
            "{publish}"
        );
        assert!(
            publish.contains("  body: ReadableStream<Uint8Array> | AsyncIterable<SseEvent<SseEventBody>> | Iterable<SseEvent<SseEventBody>>;\n"),
            "{publish}"
        );
    }

    #[test]
    fn a_discriminated_body_frames_its_sequential_arm_with_the_encoder_it_imports() {
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "paths": { "/mixed": { "post": {
                "operationId": "sendMixed",
                "requestBody": { "required": true, "content": {
                    "application/json": { "schema": { "type": "string" } },
                    "application/jsonl": { "itemSchema": { "type": "string" } }
                } },
                "responses": { "204": { "description": "accepted" } }
            } } }
        });
        let (files, diagnostics) = emit_all_client_files(&document);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let mixed = operation_file(&files, "sendmixed");
        assert!(
            mixed.contains(
                "[\"application/jsonl\", iterableBody(\"application/jsonl\", encodeJsonLines)],"
            ),
            "{mixed}"
        );
        assert!(
            mixed.contains("import { encodeJsonLines } from \"../../runtime/serialize.js\";"),
            "{mixed}"
        );
        assert!(
            mixed.contains("{ contentType: \"application/jsonl\"; body: ReadableStream<Uint8Array> | AsyncIterable<string> | Iterable<string> }"),
            "{mixed}"
        );
        assert!(
            runtime_file(&files, "serialize.ts").contains("export function encodeJsonLines("),
            "the arm's encoder region is selected"
        );
    }

    fn positional_document(content: Value, components: Value) -> Value {
        json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "components": components,
            "paths": { "/upload": { "post": {
                "operationId": "upload",
                "requestBody": { "required": true, "content": content },
                "responses": { "204": { "description": "ok" } }
            } } }
        })
    }

    #[test]
    fn an_ordered_unnamed_multipart_body_takes_a_tuple_and_encodes_by_position() {
        // OAS 3.2 §4.15.4.6: the metadata object, then an image whose media the caller selects from `image/*`.
        let document = positional_document(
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
            json!({}),
        );
        let content = emit_validated_operation(document, "upload", true, false);
        // The metadata object renders as every inline object does, one member per line with its constraint notes.
        assert!(
            content.contains(
                "  body: [{\n    author?: string;\n    /**\n     * @remarks\n     * Constraints\n     * \n     * - format: datetime\n     */\n    created?: string;\n    copyright?: string;\n    license?: string;\n  }, { body: Blob | File; contentType: string }];\n"
            ),
            "{content}"
        );
        assert!(
            content.contains(
                r#"  body: positionalMultipartBody({
    prefix: [
      { naming: { kind: "unnamed" }, payload: "json", contentType: { kind: "fixed", value: "application/json" }, wrapper: false },
      { naming: { kind: "unnamed" }, payload: "binary", contentType: { kind: "selected", admitted: ["image/*"] }, payloads: ["binary"], wrapper: true },
    ],
    rest: null,
    required: 2,
  }, "multipart/mixed"),"#
            ),
            "{content}"
        );
        // The metadata slot is checked on its own; the image is an upload, with no schema value to check.
        assert!(
            content.contains("import { execute, positionalMultipartBody, type CallOptions, type OperationDescriptor, type Transport } from \"../../runtime/transport.js\";"),
            "{content}"
        );
        assert!(
            content.contains("  const requestIssues: Issue[] = [];\n  if (input.body != null) {\n    validateUploadRequestBodyItem0(input.body[0], [\"body\", 0], requestIssues);\n  }\n  if (requestIssues.length > 0) {\n"),
            "{content}"
        );
    }

    #[test]
    fn array_modelled_form_data_takes_a_tuple_of_one_member_objects() {
        // `submitForm`: a metadata component, an image that `{}` with a byte-only contentType makes an upload, then any number of notes.
        let document = positional_document(
            json!({ "multipart/form-data": {
                "schema": {
                    "type": "array",
                    "prefixItems": [
                        { "type": "object", "properties": { "meta": { "$ref": "#/components/schemas/Meta" } } },
                        { "type": "object", "properties": { "file": {} } }
                    ],
                    "items": { "type": "object", "properties": { "note": { "type": "string" } } }
                },
                "prefixEncoding": [{}, { "contentType": "image/png" }]
            } }),
            json!({ "schemas": { "Meta": { "type": "object", "properties": { "title": { "type": "string" } } } } }),
        );
        let content = emit_validated_operation(document, "upload", true, false);
        assert!(
            content.contains(
                "  body: [{ meta: Meta }, { file: Blob | File }, ...{ note: string }[]];\n"
            ),
            "{content}"
        );
        assert!(
            content.contains(
                r#"  body: positionalMultipartBody({
    prefix: [
      { naming: { kind: "named", name: "meta" }, payload: "json", contentType: { kind: "fixed", value: "application/json" }, wrapper: false },
      { naming: { kind: "named", name: "file" }, payload: "binary", contentType: { kind: "fixed", value: "image/png" }, wrapper: false, filename: true },
    ],
    rest: { naming: { kind: "named", name: "note" }, payload: "text", contentType: { kind: "fixed", value: "text/plain" }, wrapper: false },
    required: 2,
  }, "multipart/form-data"),"#
            ),
            "{content}"
        );
        assert!(
            content.contains("import type { Meta } from \"../../types/components/meta.js\";"),
            "{content}"
        );
    }

    #[test]
    fn array_modelled_form_data_lets_the_caller_name_its_rest_parts() {
        // A rest of `{}` names no part, so the caller names each one; its value is an upload by the default table. The first slot's property needs quoting, and the second slot's upload takes the media the caller chooses and an optional filename.
        let document = positional_document(
            json!({ "multipart/form-data": {
                "schema": {
                    "type": "array",
                    "prefixItems": [
                        { "type": "object", "properties": { "x-meta": { "type": "string" } } },
                        { "type": "object", "properties": { "photo": { "type": "string", "format": "binary" } } }
                    ],
                    "items": {}
                },
                "prefixEncoding": [{}, { "contentType": "image/png, image/jpeg" }]
            } }),
            json!({}),
        );
        let content = emit_validated_operation(document, "upload", true, false);
        assert!(
            content.contains(
                "  body: [{ \"x-meta\": string }, { photo: { body: Blob | File; contentType: \"image/png\" | \"image/jpeg\"; filename?: string } }, ...{ [name: string]: Blob | File }[]];\n"
            ),
            "{content}"
        );
        assert!(
            content.contains(
                r#"      { naming: { kind: "named", name: "photo" }, payload: "binary", contentType: { kind: "selected", admitted: ["image/png", "image/jpeg"] }, payloads: ["binary", "binary"], wrapper: true, filename: true },
    ],
    rest: { naming: { kind: "caller" }, payload: "binary", contentType: { kind: "fixed", value: "application/octet-stream" }, wrapper: false, filename: true },"#
            ),
            "{content}"
        );
    }

    #[test]
    fn an_ordered_multipart_body_takes_its_declared_part_headers() {
        // OAS 3.2 §4.15.4.7, with its `type` parameter quoted as RFC 9110 requires for a value containing `/`.
        let headers = || {
            json!({
                "Content-ID": { "$ref": "#/components/headers/RFC2557NoContentId" },
                "Content-Location": { "$ref": "#/components/headers/RFC2557ContentLocation" }
            })
        };
        let document = positional_document(
            json!({ "multipart/related; type=\"text/html\"": {
                "schema": {
                    "prefixItems": [{ "type": "string" }],
                    "items": { "anyOf": [
                        { "type": "string" },
                        { "$comment": "To allow binary, this must always pass" }
                    ] }
                },
                "prefixEncoding": [{ "contentType": "text/html", "headers": headers() }],
                "itemEncoding": { "contentType": "text/css,text/javascript,image/*", "headers": headers() }
            } }),
            json!({ "headers": {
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
            } }),
        );
        let content = emit_validated_operation(document, "upload", true, false);
        // The rest's `anyOf` constrains nothing, so the caller picks its media per part: a string for CSS or JavaScript, or an upload under a type it names from `image/*`, each with the declared headers.
        assert!(
            content.contains(
                r#"body: [{ body: string; headers: { "Content-Location": string } }, ...({ body: string; contentType: "text/css" | "text/javascript"; headers: { "Content-Location": string } } | { body: Blob | File; contentType: `image/${string}`; headers: { "Content-Location": string } })[]];"#
            ),
            "{content}"
        );
        assert!(
            content.contains(
                r#"  body: positionalMultipartBody({
    prefix: [
      { naming: { kind: "unnamed" }, payload: "text", contentType: { kind: "fixed", value: "text/html" }, wrapper: true, headers: [{ name: "Content-Location", required: true }] },
    ],
    rest: { naming: { kind: "unnamed" }, payload: "text", contentType: { kind: "selected", admitted: ["text/css", "text/javascript", "image/*"] }, payloads: ["text", "text", "binary"], wrapper: true, headers: [{ name: "Content-Location", required: true }] },
    required: 1,
  }, "multipart/related;type=\"text/html\""),"#
            ),
            "{content}"
        );
    }

    #[test]
    fn a_part_carrying_a_multipart_body_oasts_does_not_frame_takes_the_callers_boundary() {
        let document = positional_document(
            json!({ "multipart/mixed": {
                "schema": {
                    "type": "array",
                    "prefixItems": [{}, {}, { "type": "object" }, {}, { "type": "string", "format": "binary" }, {}]
                },
                "prefixEncoding": [
                    { "contentType": "multipart/mixed" },
                    { "contentType": "text/plain, multipart/mixed" },
                    { "contentType": "multipart/related; boundary=abc; type=\"text/html\"" },
                    { "contentType": "image/png, multipart/mixed" },
                    { "contentType": "multipart/mixed" },
                    { "contentType": "multipart/mixed; note=a`$b" }
                ]
            } }),
            json!({}),
        );
        let (files, _) = emit_validated_files(&document, true, false);
        let content = operation_file(&files, "upload");
        // Each such media type is a template literal of the declared type, a declared boundary left out, so a `contentType` without a boundary fails to compile; an upload and a list of byte media take it too.
        assert!(
            content.contains(
                r#"body: [{ body: Blob | File; contentType: `multipart/mixed; boundary=${string}` }, { body: string; contentType: "text/plain" } | { body: Blob | File; contentType: `multipart/mixed; boundary=${string}` }, { body: Blob | File; contentType: `multipart/related; type="text/html"; boundary=${string}` }, { body: Blob | File; contentType: "image/png" | `multipart/mixed; boundary=${string}` }, { body: Blob | File; contentType: `multipart/mixed; boundary=${string}` }, { body: Blob | File; contentType: `multipart/mixed; note=a\`\$b; boundary=${string}` }];"#
            ),
            "{content}"
        );
        assert!(
            content.contains(
                r#"    prefix: [
      { naming: { kind: "unnamed" }, payload: "binary", contentType: { kind: "selected", admitted: ["multipart/mixed"], callerBoundary: [true] }, payloads: ["binary"], wrapper: true },
      { naming: { kind: "unnamed" }, payload: "text", contentType: { kind: "selected", admitted: ["text/plain", "multipart/mixed"], callerBoundary: [false, true] }, payloads: ["text", "binary"], wrapper: true },
      { naming: { kind: "unnamed" }, payload: "binary", contentType: { kind: "selected", admitted: ["multipart/related; boundary=abc; type=\"text/html\""], callerBoundary: [true] }, payloads: ["binary"], wrapper: true },
      { naming: { kind: "unnamed" }, payload: "binary", contentType: { kind: "selected", admitted: ["image/png", "multipart/mixed"], callerBoundary: [false, true] }, payloads: ["binary", "binary"], wrapper: true },
      { naming: { kind: "unnamed" }, payload: "binary", contentType: { kind: "selected", admitted: ["multipart/mixed"], callerBoundary: [true] }, payloads: ["binary"], wrapper: true },
      { naming: { kind: "unnamed" }, payload: "binary", contentType: { kind: "selected", admitted: ["multipart/mixed; note=a`$b"], callerBoundary: [true] }, payloads: ["binary"], wrapper: true },
    ],"#
            ),
            "{content}"
        );
        // The check of a part mixing text and bytes matches a byte media as the encoder does, whatever boundary the caller names.
        assert!(
            content.contains(
                r#"if (!selectsUploadMedia(input.body[1]?.contentType, ["text/plain", "multipart/mixed"], ["text", "binary"], [false, true])) {"#
            ),
            "{content}"
        );

        let by_name = |version: &str, part: Value| {
            json!({
                "openapi": version,
                "info": { "title": "t", "version": "1" },
                "paths": { "/upload": { "post": {
                    "operationId": "upload",
                    "requestBody": { "required": true, "content": { "multipart/form-data": {
                        "schema": { "type": "object", "required": ["archive"], "properties": { "archive": part } },
                        "encoding": { "archive": { "contentType": "multipart/mixed" } }
                    } } },
                    "responses": { "204": { "description": "ok" } }
                } } }
            })
        };
        let (files, _) = emit_validated_files(&by_name("3.2.0", json!({})), true, false);
        let content = operation_file(&files, "upload");
        assert!(
            content.contains(
                "    archive: { body: Blob | File; contentType: `multipart/mixed; boundary=${string}`; filename?: string };"
            ),
            "{content}"
        );
        assert!(
            content.contains(
                r#"{ name: "archive", required: true, repeated: false, wrapper: true, payload: "binary", contentType: { kind: "selected", admitted: ["multipart/mixed"], callerBoundary: [true] }, payloads: ["binary"], filename: true },"#
            ),
            "{content}"
        );
        // Before OpenAPI 3.2 an upload under a multipart media type is the caller's bytes too, so the caller names their boundary; a value part keeps its fixed media type.
        for version in ["3.0.3", "3.1.0"] {
            let (files, _) = emit_validated_files(
                &by_name(version, json!({ "type": "string", "format": "binary" })),
                true,
                false,
            );
            let content = operation_file(&files, "upload");
            assert!(
                content.contains(
                    "    archive: { body: Blob | File; contentType: `multipart/mixed; boundary=${string}`; filename?: string };"
                ),
                "{version}: {content}"
            );
            assert!(
                content.contains(
                    r#"{ name: "archive", required: true, repeated: false, wrapper: true, payload: "binary", contentType: { kind: "selected", admitted: ["multipart/mixed"], callerBoundary: [true] }, payloads: ["binary"], filename: true },"#
                ),
                "{version}: {content}"
            );
            let (files, _) =
                emit_validated_files(&by_name(version, json!({ "type": "string" })), true, false);
            let content = operation_file(&files, "upload");
            assert!(
                content.contains("    archive: string;"),
                "{version}: {content}"
            );
            assert!(
                content.contains(
                    r#"{ name: "archive", required: true, repeated: false, wrapper: false, payload: "text", contentType: { kind: "fixed", value: "multipart/mixed" }, filename: false },"#
                ),
                "{version}: {content}"
            );
        }
    }

    #[test]
    fn every_multipart_media_a_3_2_part_lists_takes_the_callers_boundary_whatever_its_payload() {
        let document = positional_document(
            json!({ "multipart/mixed": {
                "schema": {
                    "type": "array",
                    "prefixItems": [{ "type": "string", "format": "binary" }, { "type": "string" }, { "type": "object" }]
                },
                "prefixEncoding": [
                    { "contentType": "image/png, multipart/mixed" },
                    { "contentType": "text/plain, multipart/mixed" },
                    { "contentType": "application/json, multipart/related" }
                ]
            } }),
            json!({}),
        );
        let (files, _) = emit_validated_files(&document, true, false);
        let content = operation_file(&files, "upload");
        // An upload stays bytes, a string stays text and an object stays JSON under every listed media: only the multipart one's `contentType` changes.
        assert!(
            content.contains(
                r#"body: [{ body: Blob | File; contentType: "image/png" | `multipart/mixed; boundary=${string}` }, { body: string; contentType: "text/plain" | `multipart/mixed; boundary=${string}` }, { body: { [key: string]: unknown }; contentType: "application/json" | `multipart/related; boundary=${string}` }];"#
            ),
            "{content}"
        );
        assert!(
            content.contains(
                r#"    prefix: [
      { naming: { kind: "unnamed" }, payload: "binary", contentType: { kind: "selected", admitted: ["image/png", "multipart/mixed"], callerBoundary: [false, true] }, payloads: ["binary", "binary"], wrapper: true },
      { naming: { kind: "unnamed" }, payload: "text", contentType: { kind: "selected", admitted: ["text/plain", "multipart/mixed"], callerBoundary: [false, true] }, payloads: ["text", "text"], wrapper: true },
      { naming: { kind: "unnamed" }, payload: "json", contentType: { kind: "selected", admitted: ["application/json", "multipart/related"], callerBoundary: [false, true] }, payloads: ["json", "json"], wrapper: true },
    ],"#
            ),
            "{content}"
        );

        let by_name = |part: Value| {
            json!({
                "openapi": "3.2.0",
                "info": { "title": "t", "version": "1" },
                "paths": { "/upload": { "post": {
                    "operationId": "upload",
                    "requestBody": { "required": true, "content": { "multipart/form-data": {
                        "schema": { "type": "object", "required": ["archive"], "properties": { "archive": part } },
                        "encoding": { "archive": { "contentType": "image/png, multipart/mixed" } }
                    } } },
                    "responses": { "204": { "description": "ok" } }
                } } }
            })
        };
        let (files, _) = emit_validated_files(
            &by_name(json!({ "type": "string", "format": "binary" })),
            true,
            false,
        );
        let content = operation_file(&files, "upload");
        assert!(
            content.contains(
                "    archive: { body: Blob | File; contentType: \"image/png\" | `multipart/mixed; boundary=${string}`; filename?: string };"
            ),
            "{content}"
        );
        assert!(
            content.contains(
                r#"{ name: "archive", required: true, repeated: false, wrapper: true, payload: "binary", contentType: { kind: "selected", admitted: ["image/png", "multipart/mixed"], callerBoundary: [false, true] }, payloads: ["binary", "binary"], filename: true },"#
            ),
            "{content}"
        );
        // By name one payload serves every listed media, so a part that constrains nothing stays text under both.
        let (files, _) = emit_validated_files(&by_name(json!({})), true, false);
        let content = operation_file(&files, "upload");
        assert!(
            content.contains(
                "    archive: { body: unknown; contentType: \"image/png\" | `multipart/mixed; boundary=${string}` };"
            ),
            "{content}"
        );
        assert!(
            content.contains(
                r#"{ name: "archive", required: true, repeated: false, wrapper: true, payload: "text", contentType: { kind: "selected", admitted: ["image/png", "multipart/mixed"], callerBoundary: [false, true] }, payloads: ["text", "text"], filename: false },"#
            ),
            "{content}"
        );
    }

    #[test]
    fn a_multipart_range_a_part_lists_is_typed_with_the_boundary_its_body_needs() {
        let document = positional_document(
            json!({ "multipart/mixed": {
                "schema": {
                    "type": "array",
                    "prefixItems": [{}, {}, { "type": "string", "format": "binary" }, {}, {}, { "type": "string", "format": "binary" }, {}]
                },
                "prefixEncoding": [
                    { "contentType": "multipart/*" },
                    { "contentType": "text/plain, multipart/*" },
                    { "contentType": "multipart/*" },
                    { "contentType": "multipart/mixed, */*" },
                    { "contentType": "image/png, multipart/*" },
                    { "contentType": "image/*, multipart/*" },
                    { "contentType": "text/*, multipart/*" }
                ]
            } }),
            json!({}),
        );
        let (files, _) = emit_validated_files(&document, true, false);
        let content = operation_file(&files, "upload");
        // The range takes `multipart/${string}; boundary=${string}` whatever its payload; `*/*` and `text/*` leave the type any string, which no template can narrow.
        assert!(
            content.contains(
                r#"body: [{ body: string; contentType: `multipart/${string}; boundary=${string}` }, { body: string; contentType: "text/plain" | `multipart/${string}; boundary=${string}` }, { body: Blob | File; contentType: `multipart/${string}; boundary=${string}` }, { body: Blob | File; contentType: `multipart/mixed; boundary=${string}` } | { body: string; contentType: string }, { body: Blob | File; contentType: "image/png" } | { body: string; contentType: `multipart/${string}; boundary=${string}` }, { body: Blob | File; contentType: `image/${string}` | `multipart/${string}; boundary=${string}` }, { body: string; contentType: string }];"#
            ),
            "{content}"
        );
        // Neither range is marked: the runtime requires the boundary of any multipart type matched by a range.
        assert!(
            content.contains(
                r#"{ naming: { kind: "unnamed" }, payload: "text", contentType: { kind: "selected", admitted: ["text/plain", "multipart/*"] }, payloads: ["text", "text"], wrapper: true },"#
            ),
            "{content}"
        );

        // A urlencoded field's media type names how its value is written, and no boundary is sent for it, so the range stays any string there.
        let form = json!({
            "schema": { "type": "object", "properties": { "s": { "type": "string" } } },
            "encoding": { "s": { "contentType": "text/plain, multipart/*" } }
        });
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/form": { "post": {
                    "operationId": "sendForm",
                    "requestBody": { "required": true, "content": { "application/x-www-form-urlencoded": form } },
                    "responses": { "204": { "description": "ok" } }
                } },
                "/query": { "get": {
                    "operationId": "query",
                    "parameters": [{ "name": "q", "in": "querystring", "required": true, "content": { "application/x-www-form-urlencoded": form } }],
                    "responses": { "204": { "description": "ok" } }
                } }
            }
        });
        let (files, _) = emit_validated_files(&document, true, false);
        for id in ["sendform", "query"] {
            let content = operation_file(&files, id);
            assert!(
                content.contains("    s?: { body: string; contentType: string };"),
                "{content}"
            );
        }
    }

    #[test]
    fn a_positional_body_renders_optional_slots_and_a_rest_of_a_union() {
        let document = positional_document(
            json!({ "multipart/mixed": {
                "schema": {
                    "type": "array",
                    "prefixItems": [{ "type": "string" }],
                    "items": { "type": ["string", "integer"] }
                },
                "prefixEncoding": [{}, { "contentType": "image/png" }, { "headers": { "X-Seq": { "schema": { "type": "integer" } } } }],
                "itemEncoding": {}
            } }),
            json!({}),
        );
        let content = emit_validated_operation(document, "upload", true, false);
        // `prefixEncoding` past `prefixItems` adds optional slots of the rest schema; an optional slot and a rest of a union are parenthesized, and an optional header is optional in its wrapper.
        assert!(
            content.contains(
                r#"body: [string, (string | number)?, { body: string | number; headers: { "X-Seq"?: number } }?, ...(string | number)[]];"#
            ),
            "{content}"
        );
    }

    #[test]
    fn a_part_mixing_text_and_byte_media_checks_its_text_and_skips_an_upload() {
        // `minProperties` narrows no primitive type, so the parts stay mixed and a string passes it, while a `Blob` is an object with no own properties that the check would refuse; the second part extends the prefix from the rest, so it is optional.
        let document = positional_document(
            json!({ "multipart/mixed": {
                "schema": {
                    "type": "array",
                    "prefixItems": [{ "minProperties": 1 }],
                    "items": { "minProperties": 1 }
                },
                "prefixEncoding": [
                    { "contentType": "text/plain, image/png" },
                    { "contentType": "text/plain, image/png" }
                ],
                "itemEncoding": { "contentType": "text/css, image/*" }
            } }),
            json!({}),
        );
        let content = emit_validated_operation(document, "upload", true, false);
        // The skip asks the runtime whether the named `contentType` selects a byte media, by the matching the encoder applies, rather than whether the value is a `Blob`.
        assert!(
            content.contains(
                r#"  if (input.body != null) {
    if (!selectsUploadMedia(input.body[0]?.contentType, ["text/plain", "image/png"], ["text", "binary"])) {
      validateUploadRequestBodyItem0(input.body[0]?.body, ["body", 0, "body"], requestIssues);
    }
    if (input.body[1]?.body !== undefined && !selectsUploadMedia(input.body[1]?.contentType, ["text/plain", "image/png"], ["text", "binary"])) {
      validateUploadRequestBodyItem1(input.body[1]?.body, ["body", 1, "body"], requestIssues);
    }
    const [, , ...bodyItems] = input.body;
    for (const [index, item] of bodyItems.entries()) {
      if (!selectsUploadMedia(item?.contentType, ["text/css", "image/*"], ["text", "binary"])) {
        validateUploadRequestBodyItems(item?.body, ["body", 2 + index, "body"], requestIssues);
      }
    }
  }
"#
            ),
            "{content}"
        );
        assert!(
            content.contains(
                "import { execute, positionalMultipartBody, selectsUploadMedia, type CallOptions, type OperationDescriptor, type Transport } from \"../../runtime/transport.js\";"
            ),
            "{content}"
        );
        // A named part of array-modelled form data names its media inside its member, and a part whose media all take text imports nothing.
        let document = positional_document(
            json!({ "multipart/form-data": {
                "schema": {
                    "type": "array",
                    "prefixItems": [
                        { "type": "object", "properties": { "doc": { "minProperties": 1 } } },
                        { "type": "object", "properties": { "title": { "minProperties": 1 } } }
                    ],
                    "items": { "type": "object", "properties": { "note": { "minProperties": 1 } } }
                },
                "prefixEncoding": [
                    { "contentType": "application/json, image/png" },
                    { "contentType": "text/plain, text/markdown" }
                ],
                "itemEncoding": { "contentType": "text/plain, image/png" }
            } }),
            json!({}),
        );
        let content = emit_validated_operation(document, "upload", true, false);
        assert!(
            content.contains(
                r#"  if (input.body != null) {
    if (!selectsUploadMedia(input.body[0]?.doc?.contentType, ["application/json", "image/png"], ["json", "binary"])) {
      validateUploadRequestBodyItem0(input.body[0]?.doc?.body, ["body", 0, "doc", "body"], requestIssues);
    }
    validateUploadRequestBodyItem1(input.body[1]?.title?.body, ["body", 1, "title", "body"], requestIssues);
    const [, , ...bodyItems] = input.body;
    for (const [index, item] of bodyItems.entries()) {
      if (!selectsUploadMedia(item?.note?.contentType, ["text/plain", "image/png"], ["text", "binary"])) {
        validateUploadRequestBodyItems(item?.note?.body, ["body", 2 + index, "note", "body"], requestIssues);
      }
    }
  }
"#
            ),
            "{content}"
        );
        let text_only = positional_document(
            json!({ "multipart/mixed": {
                "schema": { "type": "array", "prefixItems": [{ "minProperties": 1 }] },
                "prefixEncoding": [{ "contentType": "text/plain, text/markdown" }]
            } }),
            json!({}),
        );
        let content = emit_validated_operation(text_only, "upload", true, false);
        assert!(!content.contains("selectsUploadMedia"), "{content}");
    }

    #[test]
    fn a_part_mixing_text_and_byte_media_takes_a_wrapper_per_media() {
        let document = positional_document(
            json!({ "multipart/form-data": {
                "schema": {
                    "type": "array",
                    "prefixItems": [
                        { "type": "object", "properties": { "doc": {} } },
                        { "type": "object", "properties": { "data": {} } },
                        { "type": "object", "properties": { "parts": {
                            "type": "object",
                            "properties": { "pages": { "type": "array", "items": {} } }
                        } } }
                    ],
                    "items": {}
                },
                "prefixEncoding": [
                    { "contentType": "text/plain, image/png, text/markdown, image/*" },
                    { "contentType": "application/json, image/png" },
                    { "contentType": "multipart/form-data", "encoding": { "pages": { "contentType": "text/html, application/pdf" } } }
                ],
                "itemEncoding": { "contentType": "text/*, image/png" }
            } }),
            json!({}),
        );
        let content = emit_validated_operation(document, "upload", true, false);
        // Text media share a member taking a string, JSON media one taking the value, and each byte media its own taking an upload, with a filename where a Content-Disposition can carry one; a byte range makes its member's contentType any type within the range and a text range any string; a nested repeated part repeats the union.
        assert!(
            content.contains(
                r#"body: [{ doc: { body: string; contentType: "text/plain" | "text/markdown" } | { body: Blob | File; contentType: "image/png"; filename?: string } | { body: Blob | File; contentType: `image/${string}`; filename?: string } }, { data: { body: unknown; contentType: "application/json" } | { body: Blob | File; contentType: "image/png"; filename?: string } }, { parts: {
    pages?: ({ body: string; contentType: "text/html" } | { body: Blob | File; contentType: "application/pdf"; filename?: string })[];
  } }, ...{ [name: string]: { body: string; contentType: string } | { body: Blob | File; contentType: "image/png"; filename?: string } }[]];"#
            ),
            "{content}"
        );
        // The runtime picks the payload of the media the caller names, and a filename travels with an upload.
        assert!(
            content.contains(
                r#"{ naming: { kind: "named", name: "doc" }, payload: "text", contentType: { kind: "selected", admitted: ["text/plain", "image/png", "text/markdown", "image/*"] }, payloads: ["text", "binary", "text", "binary"], wrapper: true, filename: true },"#
            ),
            "{content}"
        );
    }

    #[test]
    fn a_byte_range_of_a_mixed_part_takes_a_content_type_within_its_top_level_type() {
        let document = positional_document(
            json!({ "multipart/mixed": {
                "schema": { "type": "array", "prefixItems": [{}, {}] },
                "prefixEncoding": [
                    { "contentType": "text/plain, font/*" },
                    { "contentType": "text/*, x`$y/*" }
                ]
            } }),
            json!({}),
        );
        let content = emit_validated_operation(document, "upload", true, false);
        // A range's top-level type is a token, whose backtick and dollar sign the template literal escapes; a text range stays any string.
        assert!(
            content.contains(
                r#"body: [{ body: string; contentType: "text/plain" } | { body: Blob | File; contentType: `font/${string}` }, { body: string; contentType: string } | { body: Blob | File; contentType: `x\`\$y/${string}` }];"#
            ),
            "{content}"
        );
        // A part by name of form data takes one payload for every media it admits, so its upload under a range keeps any string.
        let document = positional_document(
            json!({ "multipart/form-data": {
                "schema": { "type": "object", "properties": { "file": { "type": "string", "format": "binary" } } },
                "encoding": { "file": { "contentType": "image/*" } }
            } }),
            json!({}),
        );
        let content = emit_validated_operation(document, "upload", true, false);
        assert!(
            content
                .contains("file?: { body: Blob | File; contentType: string; filename?: string };"),
            "{content}"
        );
    }

    #[test]
    fn an_unconstrained_text_part_on_the_per_media_paths_takes_a_string() {
        let document = positional_document(
            json!({ "multipart/mixed": {
                "schema": { "type": "array", "prefixItems": [
                    {},
                    {},
                    { "type": "array", "prefixItems": [{}] },
                    { "type": "object" },
                    {}
                ] },
                "prefixEncoding": [
                    { "contentType": "*/*" },
                    { "contentType": "application/*" },
                    { "contentType": "multipart/mixed", "prefixEncoding": [{ "contentType": "*/*" }] },
                    { "contentType": "*/*" },
                    { "contentType": "application/json" }
                ]
            } }),
            json!({}),
        );
        let content = emit_validated_operation(document, "upload", true, false);
        // `*/*` and `application/*` are not byte media, so their parts send text, which is a string, a nested part's included; a constrained schema and a JSON part keep their type.
        assert!(
            content.contains(
                "body: [{ body: string; contentType: string }, { body: string; contentType: string }, [{ body: string; contentType: string }], { body: { [key: string]: unknown }; contentType: string }, unknown];"
            ),
            "{content}"
        );
        // A reference to a schema that constrains nothing is a string too, though its type renders as the component's name.
        let document = positional_document(
            json!({ "multipart/mixed": {
                "schema": { "type": "array", "prefixItems": [{ "$ref": "#/components/schemas/Any" }] },
                "prefixEncoding": [{ "contentType": "application/*" }]
            } }),
            json!({ "schemas": { "Any": {} } }),
        );
        let content = emit_validated_operation(document, "upload", true, false);
        assert!(
            content.contains("body: [{ body: string; contentType: string }];"),
            "{content}"
        );
        let document = positional_document(
            json!({ "multipart/form-data": {
                "schema": { "type": "object", "properties": { "any": {} } },
                "encoding": { "any": { "contentType": "*/*" } }
            } }),
            json!({}),
        );
        let content = emit_validated_operation(document, "upload", true, false);
        // A part by name keeps its schema's type.
        assert!(
            content.contains("any?: { body: unknown; contentType: string };"),
            "{content}"
        );
        // A part of array-modelled form data, and a part by name of a nested form-data part, take a payload per media, so they take a string too.
        let document = positional_document(
            json!({ "multipart/form-data": {
                "schema": { "type": "array", "prefixItems": [
                    { "type": "object", "properties": { "a": {} } },
                    { "type": "object", "properties": { "b": { "type": "object", "properties": { "x": {} } } } }
                ] },
                "prefixEncoding": [
                    { "contentType": "*/*" },
                    { "contentType": "multipart/form-data", "encoding": { "x": { "contentType": "application/*" } } }
                ]
            } }),
            json!({}),
        );
        let content = emit_validated_operation(document, "upload", true, false);
        assert!(
            content.contains(
                "body: [{ a: { body: string; contentType: string } }, { b: {\n    x?: { body: string; contentType: string };\n  } }];"
            ),
            "{content}"
        );
    }

    #[test]
    fn a_nullable_part_on_the_per_media_paths_is_typed_without_null() {
        let document = positional_document(
            json!({ "multipart/mixed": {
                "schema": { "type": "array",
                    "prefixItems": [
                        { "type": ["string", "null"] },
                        { "$ref": "#/components/schemas/NonNullable" },
                        {}
                    ],
                    "items": { "type": ["object", "null"], "properties": { "a": { "type": "string" } } } },
                "prefixEncoding": [{}, {}, { "contentType": "application/json" }]
            } }),
            json!({ "schemas": {
                "NonNullable": { "type": ["object", "null"], "properties": { "id": { "type": "string" } } }
            } }),
        );
        let content = emit_validated_operation(document, "upload", true, false);
        // The encoder refuses a null part, so a nullable slot drops `null`, and a component named after the global is imported under another name; a schema constraining nothing stays `unknown`.
        assert!(
            content.contains(
                "import type { NonNullable as NonNullableBody } from \"../../types/components/nonnullable.js\";"
            ),
            "{content}"
        );
        assert!(
            content.contains(
                "body: [NonNullable<string | null>, NonNullable<NonNullableBody>, unknown, ...(NonNullable<{\n    a?: string;\n  } | null>)[]];"
            ),
            "{content}"
        );
        // A part by name keeps the schema's type, so a component named after the global is imported under its own name.
        let document = positional_document(
            json!({ "multipart/form-data": {
                "schema": { "type": "object", "properties": {
                    "note": { "type": ["string", "null"] },
                    "ref": { "$ref": "#/components/schemas/NonNullable" }
                } }
            } }),
            json!({ "schemas": { "NonNullable": { "type": "string" } } }),
        );
        let content = emit_validated_operation(document, "upload", true, false);
        assert!(content.contains("note?: string | null;"), "{content}");
        assert!(
            content.contains(
                "import type { NonNullable } from \"../../types/components/nonnullable.js\";"
            ),
            "{content}"
        );
        assert!(content.contains("ref?: NonNullable;"), "{content}");
        // A part of a nested form-data part is sent by media too, so its nullable field drops `null` and the global stays reserved.
        let document = positional_document(
            json!({ "multipart/mixed": {
                "schema": { "type": "array", "prefixItems": [
                    { "type": "object", "properties": { "note": { "type": ["string", "null"] }, "ref": { "$ref": "#/components/schemas/NonNullable" } } }
                ] },
                "prefixEncoding": [{ "contentType": "multipart/form-data", "encoding": { "note": { "contentType": "text/plain" } } }]
            } }),
            json!({ "schemas": { "NonNullable": { "type": "string" } } }),
        );
        let content = emit_validated_operation(document, "upload", true, false);
        assert!(
            content.contains(
                "import type { NonNullable as NonNullableBody } from \"../../types/components/nonnullable.js\";"
            ),
            "{content}"
        );
        assert!(
            content
                .contains("    note?: NonNullable<string | null>;\n    ref?: NonNullableBody;\n"),
            "{content}"
        );
    }

    #[test]
    fn a_positional_body_checks_its_array_keywords_over_the_parts_sent() {
        let document = positional_document(
            json!({ "multipart/mixed": {
                "schema": { "type": "array", "items": { "type": "string" }, "minItems": 3, "maxItems": 3 },
                "itemEncoding": { "contentType": "text/plain" }
            } }),
            json!({}),
        );
        let content = emit_validated_operation(document, "upload", true, false);
        // `minItems` requires three parts in the tuple, and the count is checked after each part's own schema.
        assert!(
            content.contains("body: [string, string, string, ...string[]];"),
            "{content}"
        );
        assert!(
            content.contains(
                "  if (input.body != null) {\n    for (const [index, item] of input.body.entries()) {\n      validateUploadRequestBodyItems(item, [\"body\", index], requestIssues);\n    }\n    validateUploadRequestBodyParts(positionalPartValues(input.body, [], { wrapped: false }), [\"body\"], requestIssues);\n  }\n"
            ),
            "{content}"
        );
        assert!(
            content.contains(
                "import { execute, positionalMultipartBody, positionalPartValues, type CallOptions"
            ),
            "{content}"
        );
        // Array-modelled form data reads each part's value through its name, a wrapper or the one member a caller names; `minItems` makes an optional slot past `prefixItems` required, and the parts of an optional body are checked only when it is present.
        let mut document = positional_document(
            json!({ "multipart/form-data": {
                "schema": { "type": "array",
                    "prefixItems": [{ "type": "object", "properties": { "doc": {} } }],
                    "items": {},
                    "minItems": 2,
                    "uniqueItems": true,
                    "contains": { "type": "string" },
                    "minContains": 1 },
                "prefixEncoding": [{ "contentType": "text/plain, image/png" }, {}]
            } }),
            json!({}),
        );
        document["paths"]["/upload"]["post"]["requestBody"]["required"] = json!(false);
        let (files, diagnostics) = emit_validated_files(&document, true, false);
        let codes: Vec<_> = diagnostics
            .iter()
            .map(|d| (d.code, d.json_pointer.as_deref()))
            .collect();
        assert_eq!(
            codes,
            [
                (
                    "OASTS2201",
                    Some(
                        "/paths/~1upload/post/requestBody/content/multipart~1form-data/schema/contains"
                    )
                ),
                (
                    "OASTS2201",
                    Some(
                        "/paths/~1upload/post/requestBody/content/multipart~1form-data/schema/minContains"
                    )
                ),
            ]
        );
        let content = operation_file(&files, "upload");
        assert!(
            content.contains(
                "  if (input.body != null) {\n    validateUploadRequestBodyParts(positionalPartValues(input.body, [{ key: \"doc\", wrapped: true }, { caller: true, wrapped: false }], { caller: true, wrapped: false }), [\"body\"], requestIssues);\n  }\n"
            ),
            "{content}"
        );
        assert!(
            content.contains("body?: [{ doc: { body: string; contentType: \"text/plain\" } | { body: Blob | File; contentType: \"image/png\"; filename?: string } }, { [name: string]: Blob | File }, ...{ [name: string]: Blob | File }[]];"),
            "{content}"
        );
        // A large `minItems` adds at most eight rest elements to the tuple, and a schema without array keywords is not checked as a whole.
        let document = positional_document(
            json!({ "multipart/mixed": {
                "schema": { "type": "array", "items": { "type": "string" }, "minItems": 20 },
                "itemEncoding": { "contentType": "text/plain" }
            } }),
            json!({}),
        );
        let content = emit_validated_operation(document, "upload", true, false);
        assert!(
            content.contains(&format!("body: [{}...string[]];", "string, ".repeat(8))),
            "{content}"
        );
        let document = positional_document(
            json!({ "multipart/mixed": {
                "schema": { "type": "array", "items": { "type": "string" } },
                "itemEncoding": { "contentType": "text/plain" }
            } }),
            json!({}),
        );
        let content = emit_validated_operation(document, "upload", true, false);
        assert!(!content.contains("positionalPartValues"), "{content}");
        // `maxItems` or `uniqueItems` on its own is a whole-body check too.
        for schema in [
            json!({ "type": "array", "items": { "type": "string" }, "maxItems": 2 }),
            json!({ "type": "array", "items": { "type": "string" }, "uniqueItems": true }),
        ] {
            let document = positional_document(
                json!({ "multipart/mixed": { "schema": schema, "itemEncoding": { "contentType": "text/plain" } } }),
                json!({}),
            );
            let content = emit_validated_operation(document, "upload", true, false);
            assert!(
                content.contains("  validateUploadRequestBodyParts(positionalPartValues(input.body, [], { wrapped: false }), [\"body\"], requestIssues);\n"),
                "{content}"
            );
        }
        // A closed tuple has no rest to read past its prefix.
        let document = positional_document(
            json!({ "multipart/mixed": {
                "schema": { "type": "array", "prefixItems": [{ "type": "string" }, { "type": "string" }], "items": false, "uniqueItems": true },
                "prefixEncoding": [{ "contentType": "text/plain" }, { "contentType": "text/plain" }]
            } }),
            json!({}),
        );
        let content = emit_validated_operation(document, "upload", true, false);
        assert!(
            content.contains("  validateUploadRequestBodyParts(positionalPartValues(input.body, [{ wrapped: false }, { wrapped: false }], null), [\"body\"], requestIssues);\n"),
            "{content}"
        );
        // `contains` on its own is still a whole-body check.
        let document = positional_document(
            json!({ "multipart/mixed": {
                "schema": { "type": "array", "items": { "type": "string" }, "contains": { "const": "x" } },
                "itemEncoding": { "contentType": "text/plain" }
            } }),
            json!({}),
        );
        let (files, _) = emit_validated_files(&document, true, false);
        let content = operation_file(&files, "upload");
        assert!(
            content.contains("  validateUploadRequestBodyParts(positionalPartValues(input.body, [], { wrapped: false }), [\"body\"], requestIssues);\n"),
            "{content}"
        );
    }

    #[test]
    fn a_positional_body_parenthesizes_an_intersection_slot() {
        let both = || json!({ "allOf": [{ "$ref": "#/components/schemas/A" }, { "$ref": "#/components/schemas/B" }] });
        let document = positional_document(
            json!({ "multipart/mixed": {
                "schema": { "type": "array", "prefixItems": [{ "type": "string" }], "items": both() },
                "prefixEncoding": [{}, {}]
            } }),
            json!({ "schemas": {
                "A": { "type": "object", "properties": { "a": { "type": "string" } } },
                "B": { "type": "object", "properties": { "b": { "type": "string" } } }
            } }),
        );
        let content = emit_validated_operation(document, "upload", true, false);
        assert!(
            content.contains("body: [string, (A & B)?, ...(A & B)[]];"),
            "{content}"
        );
        assert!(renders_top_level_intersection("A & B"));
        assert!(!renders_top_level_intersection("{ both?: A & B }"));
        assert!(!renders_top_level_intersection("(A & B)[]"));
        assert!(!renders_top_level_intersection("&"));
        assert!(!renders_top_level_intersection("& b"));
        assert!(!renders_top_level_intersection("a& b"));
        assert!(!renders_top_level_intersection("\"a&b\""));
    }

    #[test]
    fn a_positional_body_with_an_empty_prefix_takes_one_rest_element_then_the_rest() {
        let document = positional_document(
            json!({ "multipart/mixed": {
                "schema": { "type": "array", "items": { "$ref": "#/components/schemas/Note" } },
                "itemEncoding": { "headers": { "X-Note-Id": { "required": true, "schema": { "$ref": "#/components/schemas/NoteId" } } } }
            } }),
            json!({ "schemas": {
                "Note": { "type": "object", "properties": { "text": { "type": "string" } } },
                "NoteId": { "type": "string" }
            } }),
        );
        let content = emit_validated_operation(document, "upload", true, false);
        assert!(
            content.contains(r#"body: [{ body: Note; headers: { "X-Note-Id": NoteId } }, ...{ body: Note; headers: { "X-Note-Id": NoteId } }[]];"#),
            "{content}"
        );
        // The part schema's and the header schema's components are imported for the input type.
        assert!(
            content.contains(
                "import type { Note } from \"../../types/components/note.js\";\nimport type { NoteId } from \"../../types/components/noteid.js\";\n"
            ),
            "{content}"
        );
        assert!(content.contains("    rest: { naming: { kind: \"unnamed\" }, payload: \"json\", contentType: { kind: \"fixed\", value: \"application/json\" }, wrapper: true, headers: [{ name: \"X-Note-Id\", required: true }] },\n    required: 0,\n"), "{content}");
    }

    #[test]
    fn a_positional_body_whose_schema_requires_no_part_takes_at_least_one() {
        // A multipart body carries one or more parts (RFC 2046 §5.1.1): the first optional slot becomes required when no slot is, and the slots past a required one stay optional.
        for (content, body) in [
            (
                json!({ "multipart/mixed": {
                    "schema": { "type": "array", "items": { "type": "string" } },
                    "prefixEncoding": [{ "contentType": "text/markdown" }, { "contentType": "text/plain" }]
                } }),
                "body: [string, string?, ...string[]];",
            ),
            (
                json!({ "multipart/mixed": {
                    "schema": { "type": "array", "prefixItems": [{ "type": "string" }], "items": { "type": "string" } },
                    "prefixEncoding": [{}, { "contentType": "text/plain" }]
                } }),
                "body: [string, string?, ...string[]];",
            ),
            (
                json!({ "multipart/mixed": {
                    "schema": { "type": "array", "prefixItems": [{ "type": "array", "items": { "type": "string" } }] },
                    "prefixEncoding": [{ "contentType": "multipart/mixed", "itemEncoding": { "contentType": "text/plain" } }]
                } }),
                "body: [[string, ...string[]]];",
            ),
        ] {
            let content = emit_validated_operation(
                positional_document(content, json!({})),
                "upload",
                true,
                false,
            );
            assert!(content.contains(body), "{content}");
        }
    }

    #[test]
    fn a_positional_body_renders_its_application_type_on_the_wire_surface() {
        // A converting query parameter gives the operation a wire input surface. An int64 text part converts nothing (its value is sent as its string form), so it keeps its application type there.
        let mut document = positional_document(
            json!({ "multipart/mixed": {
                "schema": { "type": "array", "prefixItems": [{ "type": "integer", "format": "int64" }] },
                "prefixEncoding": [{ "contentType": "text/plain" }]
            } }),
            json!({}),
        );
        document["paths"]["/upload"]["post"]["parameters"] = json!([
            { "name": "at", "in": "query", "schema": { "type": "string", "format": "date-time" } }
        ]);
        let (files, diagnostics) = emit_files_with_types(
            document,
            false,
            json!({ "dateTime": "date", "integer": "bigint" }),
        );
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let content = operation_file(&files, "upload");
        assert!(
            content.contains("export type UploadInputWire = {\n  query?: {\n    at?: string;\n  };\n  body: [bigint];\n};"),
            "{content}"
        );
    }

    #[test]
    fn a_positional_arm_of_a_content_discriminated_body_names_its_encoder() {
        let document = positional_document(
            json!({
                "multipart/mixed": { "schema": { "type": "array", "items": { "type": "string" } } },
                "application/json": { "schema": { "type": "string" } }
            }),
            json!({}),
        );
        let content = emit_validated_operation(document, "upload", true, false);
        assert!(
            content.contains(
                "  body: discriminatedBody([\n    [\"application/json\", jsonBody(\"application/json\")],\n    [\"multipart/mixed\", positionalMultipartBody({\n      prefix: [\n      ],\n      rest: "
            ),
            "{content}"
        );
        assert!(
            content.contains("{ contentType: \"multipart/mixed\"; body: [string, ...string[]] }"),
            "{content}"
        );
    }

    /// One GET operation, `read`, answering 200 with the given content.
    fn positional_response_document(content: Value, components: Value) -> Value {
        json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "components": components,
            "paths": { "/read": { "get": {
                "operationId": "read",
                "responses": { "200": { "description": "ok", "content": content } }
            } } }
        })
    }

    /// The `data` type of the 200 arm of `read`'s result.
    fn read_data_type(content: &str) -> &str {
        let start = content
            .find("| { outcome: 200; ok: true; status: 200; data: ")
            .expect("the 200 arm")
            + "| { outcome: 200; ok: true; status: 200; data: ".len();
        let end = content[start..]
            .find("; meta: ResponseMeta }")
            .expect("the arm's meta")
            + start;
        &content[start..end]
    }

    #[test]
    fn an_ordered_unnamed_multipart_response_decodes_to_a_tuple_by_position() {
        // OAS 3.2 §4.15.4.6 as a response: the metadata object, the image `{}` with `image/*` makes bytes, then any parts at all.
        let document = positional_response_document(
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
            json!({}),
        );
        let content = emit_validated_operation(document, "read", true, false);
        assert_eq!(
            read_data_type(&content),
            "[{\n    author?: string;\n    /**\n     * @remarks\n     * Constraints\n     * \n     * - format: datetime\n     */\n    created?: string;\n    copyright?: string;\n    license?: string;\n  }, Uint8Array, ...unknown[]]"
        );
        assert!(
            content.contains(
                r#"media: [["multipart/mixed", { decodeParts: decodePositionalMultipartResponse, plan: { prefix: [{ naming: { kind: "unnamed" }, payload: "json" }, { naming: { kind: "unnamed" }, payload: "binary" }], rest: { naming: { kind: "unnamed" }, payload: "wire" }, required: 2 } }]]"#
            ),
            "{content}"
        );
        assert!(
            content.contains(
                "import { decodePositionalMultipartResponse } from \"../../runtime/serialize.js\";"
            ),
            "{content}"
        );
        assert!(
            content.contains(" * - response 200 multipart/mixed: the parts decode in order into the array, part i as item i, with no Content-Disposition read. A response with fewer parts than the 2 its schema requires fails to decode. A part typed unknown decodes by its own Content-Type and is never split further, so a nested multipart part decodes to its raw bytes. A binary part decodes to Uint8Array.\n"),
            "{content}"
        );
    }

    #[test]
    fn a_streamed_multipart_response_of_images_decodes_each_part_to_bytes() {
        // OAS 3.2 §4.15.4.8: a device streams its pictures one `image/jpg` part at a time, so each part is yielded as it arrives.
        let document = positional_response_document(
            json!({ "multipart/mixed": {
                "itemSchema": { "$comment": "A single data image from the device" },
                "itemEncoding": { "contentType": "image/jpg" }
            } }),
            json!({}),
        );
        let (files, diagnostics) = emit_validated_files(&document, true, true);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let content = operation_file(&files, "read");
        assert_eq!(read_data_type(&content), "AsyncIterable<Uint8Array>");
        assert!(
            content.contains(
                r#"media: [["multipart/mixed", { multipartStream: decodeMultipartStream, plan: { slot: { naming: { kind: "unnamed" }, payload: "binary" }, limit: 67108864 }, onItem: null }]]"#
            ),
            "{content}"
        );
        assert!(
            content
                .contains("import { decodeMultipartStream } from \"../../runtime/serialize.js\";"),
            "{content}"
        );
        // A byte part has nothing a schema checks, so response validation binds no per-part check.
        assert!(
            !content.contains("validators/operations/read.js"),
            "{content}"
        );
        // The types artifact renders each part as `unknown`, as it renders a buffered multipart body, and says so.
        let types = generated_file(&files, "types/operations/read.ts");
        assert!(
            types.contains("export type ReadResponse200 = AsyncIterable<unknown>;\n"),
            "{types}"
        );
        assert!(
            types.contains(
                " * - response 200 multipart/mixed: represented as unknown in the types artifact.\n"
            ),
            "{types}"
        );
        assert!(
            content.contains(" * - response 200 multipart/mixed: each part is yielded as soon as the delimiter after it arrives, decoded as a part of a body decoded by position is, with no Content-Disposition read. A part body longer than 67108864 bytes, a part header block longer than 16384 bytes, or a stream that ends before its close delimiter fails the stream after the parts before the failure were yielded. A binary part decodes to Uint8Array.\n"),
            "{content}"
        );
        // The stream decoder reads each part with the buffered multipart decoder's functions and counts bytes with the raw stream reader's.
        let serialize = runtime_file(&files, "serialize.ts");
        for export in [
            "export function decodeMultipartStream(",
            "export function decodeMultipartResponse(",
            "export function saturatingAdd(",
        ] {
            assert!(serialize.contains(export), "{export}");
        }
    }

    #[test]
    fn a_streamed_multipart_response_is_selected_by_its_key_without_the_declared_boundary() {
        // RFC 2046 §5.1.1: the server frames each stream under a boundary of its own, which the decoder reads from the received Content-Type, so only the declared `boundary` leaves the key; `type` stays.
        let document = positional_response_document(
            json!({
                "application/json": { "schema": { "type": "string" } },
                "multipart/mixed; boundary=declared": {
                    "itemSchema": { "type": "object", "properties": { "id": { "type": "string" } } },
                    "itemEncoding": { "contentType": "application/json" }
                },
                "multipart/related; type=\"text/html\"; boundary=x": {
                    "itemSchema": {},
                    "itemEncoding": { "contentType": "text/html" }
                }
            }),
            json!({}),
        );
        let (files, diagnostics) = emit_validated_files(&document, true, true);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let content = operation_file(&files, "read");
        assert!(
            content.contains(
                r#"media: [["application/json", "json"], ["multipart/mixed", { multipartStream: decodeMultipartStream, plan: { slot: { naming: { kind: "unnamed" }, payload: "json" }, limit: 67108864 }, onItem: checkReadResponse200MultipartMixedBoundaryDeclaredPart }], ["multipart/related;type=\"text/html\"", { multipartStream: decodeMultipartStream, plan: { slot: { naming: { kind: "unnamed" }, payload: "wire" }, limit: 67108864 }, onItem: checkReadResponse200MultipartRelatedBoundaryXTypeTextHtmlPart }]], hasContentTypeDiscriminant: true"#
            ),
            "{content}"
        );
        assert!(
            content.contains("}>; contentType: \"multipart/mixed\"; meta: ResponseMeta }\n"),
            "{content}"
        );
        assert!(
            content.contains(
                r#"| { outcome: 200; ok: true; status: 200; data: AsyncIterable<unknown>; contentType: "multipart/related;type=\"text/html\""; meta: ResponseMeta }"#
            ),
            "{content}"
        );
        // The Accept header asks for each stream by the key it is selected by.
        assert!(
            content.contains(
                "  accept: \"application/json, multipart/mixed, multipart/related;type=\\\"text/html\\\"\",\n"
            ),
            "{content}"
        );
        // The checks keep the names the validators artifact declares them under, which come from the declared keys.
        assert!(
            content.contains(
                "import { validateReadResponse200ApplicationJson, validateReadResponse200MultipartMixedBoundaryDeclared, validateReadResponse200MultipartRelatedBoundaryXTypeTextHtml } from \"../../validators/operations/read.js\";"
            ),
            "{content}"
        );
        let validators = generated_file(&files, "validators/operations/read.ts");
        for name in [
            "validateReadResponse200MultipartMixedBoundaryDeclared",
            "validateReadResponse200MultipartRelatedBoundaryXTypeTextHtml",
        ] {
            assert!(
                validators.contains(&format!("export function {name}(")),
                "{validators}"
            );
        }
    }

    #[test]
    fn a_streamed_multipart_response_keeps_its_boundary_where_another_key_already_names_the_media()
    {
        // Two keys of one response are never selected by one key: a stream keeps its declared boundary where a key declared anywhere in the response, or a stream before it, already spells the media without one.
        // Only a stream shadowed by another stream is reported; one kept beside a buffered key of the same media is not.
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "paths": { "/read": { "get": {
                "operationId": "read",
                "responses": {
                    "200": { "description": "ok", "content": {
                        "multipart/mixed; boundary=a": { "itemSchema": {}, "itemEncoding": { "contentType": "image/png" } },
                        "multipart/mixed; boundary=b": { "itemSchema": {}, "itemEncoding": { "contentType": "image/png" } }
                    } },
                    "201": { "description": "created", "content": {
                        "multipart/mixed; boundary=c": { "itemSchema": {}, "itemEncoding": { "contentType": "image/png" } },
                        "multipart/mixed": { "schema": { "type": "array", "items": {} } }
                    } }
                }
            } } }
        });
        let (files, diagnostics) = emit_validated_files(&document, false, true);
        assert_eq!(
            diagnostics
                .iter()
                .map(|diagnostic| (
                    diagnostic.code,
                    diagnostic.severity,
                    diagnostic.message.as_str(),
                    diagnostic.json_pointer.as_deref()
                ))
                .collect::<Vec<_>>(),
            [(
                "OASTS5208",
                Severity::Warning,
                "response '200' media 'multipart/mixed;boundary=b' is unreachable: it streams its parts by itemSchema as 'multipart/mixed;boundary=a' does, and a boundary parameter does not distinguish media types, since the server chooses the boundary each stream is framed under, so the client decodes a 'multipart/mixed' response with 'multipart/mixed;boundary=a' unless the server happens to choose the declared boundary",
                Some("/paths/~1read/get/responses/200/content/multipart~1mixed; boundary=b"),
            )]
        );
        let content = operation_file(&files, "read");
        let stream = r#"{ multipartStream: decodeMultipartStream, plan: { slot: { naming: { kind: "unnamed" }, payload: "binary" }, limit: 67108864 }, onItem: null }"#;
        assert!(
            content.contains(&format!(
                r#"media: [["multipart/mixed", {stream}], ["multipart/mixed;boundary=b", {stream}]], hasContentTypeDiscriminant: true"#
            )),
            "{content}"
        );
        // The Accept header lists each entry by the key it is selected by.
        assert!(
            content.contains(
                "  accept: \"multipart/mixed, multipart/mixed;boundary=b, multipart/mixed;boundary=c\",\n"
            ),
            "{content}"
        );
        assert!(
            content.contains(&format!(
                r#"media: [["multipart/mixed;boundary=c", {stream}], ["multipart/mixed", {{ decodeParts: decodePositionalMultipartResponse, "#
            )),
            "{content}"
        );
    }

    #[test]
    fn a_streamed_multipart_response_declared_with_a_boundary_is_reported_where_a_stream_declared_without_one_follows()
     {
        // The stream declared without a boundary is selected by its own key wherever it is declared, so the earlier stream, which declares a boundary, is the one the client never selects.
        let document = positional_response_document(
            json!({
                "multipart/mixed; boundary=a": { "itemSchema": {}, "itemEncoding": { "contentType": "image/png" } },
                "multipart/mixed": { "itemSchema": {}, "itemEncoding": { "contentType": "image/png" } }
            }),
            json!({}),
        );
        let (files, diagnostics) = emit_validated_files(&document, false, true);
        assert_eq!(
            diagnostics
                .iter()
                .map(|diagnostic| (
                    diagnostic.code,
                    diagnostic.message.as_str(),
                    diagnostic.json_pointer.as_deref()
                ))
                .collect::<Vec<_>>(),
            [(
                "OASTS5208",
                "response '200' media 'multipart/mixed;boundary=a' is unreachable: it streams its parts by itemSchema as 'multipart/mixed' does, and a boundary parameter does not distinguish media types, since the server chooses the boundary each stream is framed under, so the client decodes a 'multipart/mixed' response with 'multipart/mixed' unless the server happens to choose the declared boundary",
                Some("/paths/~1read/get/responses/200/content/multipart~1mixed; boundary=a"),
            )]
        );
        let content = operation_file(&files, "read");
        assert!(
            content.contains("  accept: \"multipart/mixed, multipart/mixed;boundary=a\",\n"),
            "{content}"
        );
    }

    #[test]
    fn the_accept_header_keeps_the_parameters_of_every_key_that_is_not_a_multipart_stream() {
        // Only a stream's key loses its boundary: a buffered multipart key, decoded by position, keeps the boundary it declares, and a JSON key its charset.
        let document = positional_response_document(
            json!({
                "application/json; charset=utf-8": { "schema": { "type": "string" } },
                "multipart/mixed; boundary=z": { "schema": { "type": "array", "items": {} } }
            }),
            json!({}),
        );
        let content = emit_validated_operation(document, "read", false, true);
        assert!(
            content.contains(
                "  accept: \"application/json;charset=utf-8, multipart/mixed;boundary=z\",\n"
            ),
            "{content}"
        );
    }

    #[test]
    fn only_a_client_that_streams_multipart_parts_ships_the_part_stream_decoder() {
        let buffered = positional_response_document(
            json!({ "multipart/mixed": { "schema": { "type": "array", "items": {} } } }),
            json!({}),
        );
        let (files, diagnostics) = emit_validated_files(&buffered, true, false);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let serialize = runtime_file(&files, "serialize.ts");
        assert!(serialize.contains("export function decodePositionalMultipartResponse("));
        assert!(!serialize.contains("decodeMultipartStream"));
        assert!(!serialize.contains("export function saturatingAdd("));
    }

    #[test]
    fn a_streamed_byte_range_response_decodes_each_range_with_its_content_range() {
        // OAS 3.2 §4.15.4.9: every `video/mp4` range of a `multipart/byteranges` stream carries a required Content-Range (RFC 9110 §14.6).
        let document = positional_response_document(
            json!({ "multipart/byteranges": {
                "itemSchema": { "$comment": "A single range of bytes from a video" },
                "itemEncoding": {
                    "contentType": "video/mp4",
                    "headers": { "Content-Range": { "required": true, "schema": { "type": "string" } } }
                }
            } }),
            json!({}),
        );
        let content = emit_validated_operation(document, "read", true, true);
        assert_eq!(
            read_data_type(&content),
            r#"AsyncIterable<{ body: Uint8Array; headers: { "Content-Range": string } }>"#
        );
        assert!(
            content.contains(
                r#"media: [["multipart/byteranges", { multipartStream: decodeMultipartStream, plan: { slot: { naming: { kind: "unnamed" }, payload: "binary", headers: [{ name: "Content-Range", required: true }] }, limit: 67108864 }, onItem: null }]]"#
            ),
            "{content}"
        );
        assert!(
            content.contains("A binary part decodes to Uint8Array. A part whose Encoding Object declares headers decodes to an object of its body and those headers, as the raw strings received; a missing required header fails the stream.\n"),
            "{content}"
        );
    }

    #[test]
    fn a_streamed_form_data_response_checks_each_part_only_where_its_value_is_text() {
        // OAS 3.2 §4.14.5.3: each item is an object whose one property names its part; a text part is checked against the item schema, a byte part is not.
        let text = positional_response_document(
            json!({ "multipart/form-data": {
                "itemSchema": { "type": "object", "properties": { "note": { "type": "string" } } }
            } }),
            json!({}),
        );
        let (files, diagnostics) = emit_validated_files(&text, true, true);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let content = operation_file(&files, "read");
        assert_eq!(read_data_type(&content), "AsyncIterable<{ note: string }>");
        assert!(
            content.contains(
                r#"media: [["multipart/form-data", { multipartStream: decodeMultipartStream, plan: { slot: { naming: { kind: "named", name: "note" }, payload: "text" }, limit: 67108864 }, onItem: checkReadResponse200Part }]]"#
            ),
            "{content}"
        );
        assert!(
            content.contains(
                "import { validateReadResponse200 } from \"../../validators/operations/read.js\";"
            ),
            "{content}"
        );
        assert!(
            generated_file(&files, "validators/operations/read.ts")
                .contains("export function validateReadResponse200("),
        );
        let (files, diagnostics) = emit_validation_files(&text, true, true, "zod");
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert!(
            generated_file(&files, "zod/operations/read.ts")
                .contains("export function validateReadResponse200("),
        );
        let bytes = positional_response_document(
            json!({ "multipart/form-data": {
                "itemSchema": { "type": "object", "properties": { "file": {} } },
                "itemEncoding": { "contentType": "image/png" }
            } }),
            json!({}),
        );
        for engine in ["generated", "zod"] {
            let (files, diagnostics) = emit_validation_files(&bytes, true, true, engine);
            assert!(diagnostics.is_empty(), "{diagnostics:#?}");
            let content = operation_file(&files, "read");
            assert_eq!(
                read_data_type(&content),
                "AsyncIterable<{ file: Uint8Array }>"
            );
            assert!(
                content.contains(
                    r#"{ multipartStream: decodeMultipartStream, plan: { slot: { naming: { kind: "named", name: "file" }, payload: "binary" }, limit: 67108864 }, onItem: null }"#
                ),
                "{content}"
            );
            assert!(!content.contains("validateReadResponse200"), "{content}");
            assert!(
                files
                    .iter()
                    .all(|file| !file.content.contains("validateReadResponse200")),
                "{engine}"
            );
        }
    }

    #[test]
    fn a_streamed_byte_part_is_bounded_by_the_smallest_max_length_among_its_all_of_branches() {
        // Every `allOf` branch applies to the part, so the smallest `maxLength` anywhere among them bounds its bytes, not the first one found.
        let cases = [
            (
                json!({ "maxLength": 100, "allOf": [{ "$ref": "#/components/schemas/Clip" }, { "maxLength": 50 }] }),
                "50",
            ),
            (
                json!({ "allOf": [{ "maxLength": 40 }, { "allOf": [{ "maxLength": 90 }, { "maxLength": 30 }] }] }),
                "30",
            ),
            // A declared bound above the 64 MiB default still overrides it.
            (
                json!({ "allOf": [{ "maxLength": 100_000_000 }, { "maxLength": 90_000_000 }] }),
                "90000000",
            ),
            // A branch referring back to the schema it is inside adds nothing more.
            (json!({ "$ref": "#/components/schemas/Loop" }), "60"),
        ];
        let components = json!({ "schemas": {
            "Clip": { "maxLength": 70 },
            "Loop": { "allOf": [{ "$ref": "#/components/schemas/Loop" }, { "maxLength": 60 }] }
        } });
        for (item, limit) in cases {
            let document = positional_response_document(
                json!({ "multipart/mixed": {
                    "itemSchema": item,
                    "itemEncoding": { "contentType": "video/mp4" }
                } }),
                components.clone(),
            );
            let (files, diagnostics) = emit_all_client_files(&document);
            assert!(diagnostics.is_empty(), "{diagnostics:#?}");
            let content = operation_file(&files, "read");
            assert!(
                content.contains(&format!(
                    r#"media: [["multipart/mixed", {{ multipartStream: decodeMultipartStream, plan: {{ slot: {{ naming: {{ kind: "unnamed" }}, payload: "binary" }}, limit: {limit} }}, onItem: null }}]]"#
                )),
                "{content}"
            );
        }
    }

    #[test]
    fn a_streamed_multipart_response_whose_item_schema_is_false_fails_every_part_and_checks_them_only_under_response_validation()
     {
        // An item schema of `false` admits no item, so no text converts (`scalar: "never"`) and every part fails to decode in both modes; its parts are checked only under response validation, as a JSON Lines response's items are.
        let parts = positional_response_document(
            json!({ "multipart/mixed": { "itemSchema": false } }),
            json!({}),
        );
        let lines = positional_response_document(
            json!({ "application/jsonl": { "itemSchema": false } }),
            json!({}),
        );
        // Every part fails in both validation modes, so the warning is the same either way.
        let no_value = (
            "OASTS5209",
            "response '200' media 'multipart/mixed' streams its parts by itemSchema but its item schema admits no value, so every part a response streams under this media fails decoding and ends the iteration with a SequenceStreamFailure",
        );
        let (files, diagnostics) = emit_validated_files(&parts, false, true);
        assert_eq!(warned(&diagnostics), [no_value]);
        let content = operation_file(&files, "read");
        assert_eq!(read_data_type(&content), "AsyncIterable<never>");
        assert!(
            content.contains(
                r#"media: [["multipart/mixed", { multipartStream: decodeMultipartStream, plan: { slot: { naming: { kind: "unnamed" }, payload: "text", scalar: "never" }, limit: 67108864 }, onItem: checkReadResponse200Part }]]"#
            ),
            "{content}"
        );
        assert!(
            generated_file(&files, "validators/operations/read.ts").contains(
                "export function validateReadResponse200(_value: unknown, path: readonly (string | number)[], issues: Issue[], _evaluatedProperty?: (key: string) => void, _evaluatedItem?: (index: number) => void): void {\n  issues.push(issue(path, \"value not allowed\"));\n}\n"
            ),
        );
        let (files, diagnostics) = emit_validated_files(&lines, false, true);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert!(
            operation_file(&files, "read").contains(
                r#"media: [["application/jsonl", { sequence: decodeJsonSequence, framing: "json-lines", onItem: checkReadResponse200Item }]]"#
            ),
        );
        let (files, diagnostics) = emit_all_client_files(&parts);
        assert_eq!(warned(&diagnostics), [no_value]);
        let content = operation_file(&files, "read");
        assert_eq!(read_data_type(&content), "AsyncIterable<never>");
        assert!(
            content.contains(
                r#"media: [["multipart/mixed", { multipartStream: decodeMultipartStream, plan: { slot: { naming: { kind: "unnamed" }, payload: "text", scalar: "never" }, limit: 67108864 }, onItem: null }]]"#
            ),
            "{content}"
        );
        assert!(!content.contains("checkReadResponse200Part"), "{content}");
        let (files, diagnostics) = emit_all_client_files(&lines);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert!(
            operation_file(&files, "read").contains(
                r#"media: [["application/jsonl", { sequence: decodeJsonSequence, framing: "json-lines", onItem: null }]]"#
            ),
        );
    }

    /// An operation `send` whose required request body has the one media type given.
    fn streamed_request_document(version: &str, content: Value) -> Value {
        json!({
            "openapi": version,
            "info": { "title": "t", "version": "1" },
            "paths": { "/images": { "post": {
                "operationId": "send",
                "requestBody": { "required": true, "content": content },
                "responses": { "204": { "description": "ok" } }
            } } }
        })
    }

    #[test]
    fn a_multipart_request_body_streamed_by_item_schema_frames_each_upload_as_a_part() {
        // OAS 3.2 §4.15.4.8 as a request body: every image is one part, taken from the caller's iterable as the body is sent.
        let document = streamed_request_document(
            "3.2.0",
            json!({ "multipart/mixed": {
                "itemSchema": { "$comment": "A single data image from the device" },
                "itemEncoding": { "contentType": "image/jpg" }
            } }),
        );
        let (files, diagnostics) = emit_validated_files(&document, true, true);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let content = operation_file(&files, "send");
        assert!(
            content.contains(
                "export type SendInput = {\n  body: AsyncIterable<Blob | File> | Iterable<Blob | File>;\n};"
            ),
            "{content}"
        );
        assert!(
            content.contains(
                "  body: multipartStreamBody(\"multipart/mixed\", { naming: { kind: \"unnamed\" }, payload: \"binary\", contentType: { kind: \"fixed\", value: \"image/jpg\" }, wrapper: false }, encodeMultipartStream),\n"
            ),
            "{content}"
        );
        assert!(
            content.contains(
                "import { encodeMultipartStream } from \"../../runtime/serialize.js\";\n"
            ),
            "{content}"
        );
        assert!(
            content.contains("import { execute, executeOrThrow, multipartStreamBody, type CallOptions, type OperationDescriptor, type Transport } from \"../../runtime/transport.js\";\n"),
            "{content}"
        );
        // The parts are never validated, so the body binds no check.
        assert!(!content.contains("validate"), "{content}");
        let serialize = runtime_file(&files, "serialize.ts");
        assert!(
            serialize.contains("export function encodeMultipartStream("),
            "{serialize}"
        );
        assert!(!serialize.contains("decodeMultipartStream"), "{serialize}");
        let types = generated_file(&files, "types/operations/send.ts");
        assert!(
            types.contains(
                " * - request body multipart/mixed: represented as unknown in the types artifact.\n"
            ),
            "{types}"
        );
        assert!(
            types.contains("export type SendRequest = {\n  body: unknown;\n};"),
            "{types}"
        );
    }

    #[test]
    fn a_streamed_form_data_request_names_each_part_after_its_item() {
        // OAS 3.2 §4.14.5.3: the property name of each item populates its part's Content-Disposition name, and an item that names no part of its own takes the caller's one member as the name.
        for (item, input, part) in [
            (
                json!({ "type": "object", "properties": { "note": { "type": "string" } } }),
                "{ note: string }",
                "{ naming: { kind: \"named\", name: \"note\" }, payload: \"text\", contentType: { kind: \"fixed\", value: \"text/plain\" }, wrapper: false }",
            ),
            (
                json!({ "type": "object", "properties": { "file": { "contentMediaType": "image/png" } }, "required": ["file"] }),
                "{ file: Blob | File }",
                "{ naming: { kind: \"named\", name: \"file\" }, payload: \"binary\", contentType: { kind: \"fixed\", value: \"application/octet-stream\" }, wrapper: false, filename: true }",
            ),
            (
                json!({ "type": "object", "additionalProperties": { "type": "string" }, "maxProperties": 1 }),
                "{ [name: string]: string }",
                "{ naming: { kind: \"caller\" }, payload: \"text\", contentType: { kind: \"fixed\", value: \"text/plain\" }, wrapper: false }",
            ),
        ] {
            let document = streamed_request_document(
                "3.2.0",
                json!({ "multipart/form-data": { "itemSchema": item } }),
            );
            let (files, diagnostics) = emit_validated_files(&document, true, true);
            assert!(diagnostics.is_empty(), "{input}: {diagnostics:#?}");
            let content = operation_file(&files, "send");
            assert!(
                content.contains(&format!(
                    "export type SendInput = {{\n  body: AsyncIterable<{input}> | Iterable<{input}>;\n}};"
                )),
                "{content}"
            );
            assert!(
                content.contains(&format!(
                    "  body: multipartStreamBody(\"multipart/form-data\", {part}, encodeMultipartStream),\n"
                )),
                "{content}"
            );
        }
    }

    #[test]
    fn only_a_client_that_streams_multipart_request_parts_ships_the_part_stream_encoder() {
        let buffered = streamed_request_document(
            "3.2.0",
            json!({ "multipart/mixed": { "schema": { "type": "array", "items": { "type": "string" } } } }),
        );
        let (files, diagnostics) = emit_validated_files(&buffered, true, false);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert!(operation_file(&files, "send").contains("positionalMultipartBody("));
        let serialize = runtime_file(&files, "serialize.ts");
        assert!(
            serialize.contains("function buildEncapsulatedPart("),
            "{serialize}"
        );
        assert!(!serialize.contains("encodeMultipartStream"), "{serialize}");
    }

    #[test]
    fn a_streamed_byte_range_request_part_takes_its_required_content_range_beside_its_body() {
        // OAS 3.2 §4.15.4.9 as a request body: each range is sent with the Content-Range its Encoding Object requires.
        let document = streamed_request_document(
            "3.2.0",
            json!({ "multipart/byteranges": {
                "itemSchema": { "$comment": "one range" },
                "itemEncoding": {
                    "contentType": "video/mp4",
                    "headers": { "Content-Range": { "required": true, "schema": { "type": "string" } } }
                }
            } }),
        );
        let (files, diagnostics) = emit_validated_files(&document, true, true);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let content = operation_file(&files, "send");
        assert!(
            content.contains(
                r#"  body: AsyncIterable<{ body: Blob | File; headers: { "Content-Range": string } }> | Iterable<{ body: Blob | File; headers: { "Content-Range": string } }>;"#
            ),
            "{content}"
        );
        assert!(
            content.contains(
                r#"  body: multipartStreamBody("multipart/byteranges", { naming: { kind: "unnamed" }, payload: "binary", contentType: { kind: "fixed", value: "video/mp4" }, wrapper: true, headers: [{ name: "Content-Range", required: true }] }, encodeMultipartStream),"#
            ),
            "{content}"
        );
    }

    #[test]
    fn a_streamed_json_request_part_takes_its_item_schema_type_and_imports_it() {
        // An object item defaults to application/json (§4.15.1.1), and the operation module names its component, which the types artifact's `unknown` never does.
        let mut document = streamed_request_document(
            "3.2.0",
            json!({ "multipart/mixed": { "itemSchema": { "$ref": "#/components/schemas/Note" } } }),
        );
        document["components"] = json!({ "schemas": { "Note": {
            "type": "object",
            "required": ["text"],
            "properties": { "text": { "type": "string" } }
        } } });
        let (files, diagnostics) = emit_validated_files(&document, true, true);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let content = operation_file(&files, "send");
        assert!(
            content.contains("import type { Note } from \"../../types/components/note.js\";\n"),
            "{content}"
        );
        assert!(
            content.contains("  body: AsyncIterable<Note> | Iterable<Note>;\n"),
            "{content}"
        );
        assert!(
            content.contains(
                r#"  body: multipartStreamBody("multipart/mixed", { naming: { kind: "unnamed" }, payload: "json", contentType: { kind: "fixed", value: "application/json" }, wrapper: false }, encodeMultipartStream),"#
            ),
            "{content}"
        );
        let types = generated_file(&files, "types/operations/send.ts");
        assert!(!types.contains("import"), "{types}");
    }

    #[test]
    fn a_streamed_multipart_arm_of_a_discriminated_body_frames_parts_under_the_selected_media() {
        let document = streamed_request_document(
            "3.2.0",
            json!({
                "application/json": { "schema": { "type": "string" } },
                "multipart/mixed": { "itemSchema": { "type": "string" } }
            }),
        );
        let (files, diagnostics) = emit_validated_files(&document, true, false);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let content = operation_file(&files, "send");
        assert!(
            content.contains(
                r#"  body: { contentType: "application/json"; body: SendRequest["body"] } | { contentType: "multipart/mixed"; body: AsyncIterable<string> | Iterable<string> };"#
            ),
            "{content}"
        );
        assert!(
            content.contains(
                r#"    ["multipart/mixed", multipartStreamBody("multipart/mixed", { naming: { kind: "unnamed" }, payload: "text", contentType: { kind: "fixed", value: "text/plain" }, wrapper: false }, encodeMultipartStream)],"#
            ),
            "{content}"
        );
        assert!(
            content.contains(
                "import { encodeMultipartStream } from \"../../runtime/serialize.js\";\n"
            ),
            "{content}"
        );
    }

    #[test]
    fn a_nullable_streamed_request_part_is_typed_without_null() {
        // The encoder refuses a null part, so a nullable item drops `null`, and a component named after the global is imported under another name.
        let mut document = streamed_request_document(
            "3.2.0",
            json!({ "multipart/mixed": { "itemSchema": { "$ref": "#/components/schemas/NonNullable" } } }),
        );
        document["components"] = json!({ "schemas": {
            "NonNullable": { "type": ["object", "null"], "properties": { "id": { "type": "string" } } }
        } });
        let (files, diagnostics) = emit_validated_files(&document, true, false);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let content = operation_file(&files, "send");
        assert!(
            content.contains(
                "import type { NonNullable as NonNullableBody } from \"../../types/components/nonnullable.js\";\n"
            ),
            "{content}"
        );
        assert!(
            content.contains(
                "  body: AsyncIterable<NonNullable<NonNullableBody>> | Iterable<NonNullable<NonNullableBody>>;\n"
            ),
            "{content}"
        );
    }

    #[test]
    fn a_streamed_multipart_request_reserves_no_readable_stream_global() {
        // The caller hands over parts, never pre-framed bytes, so a component named `ReadableStream` keeps its own name.
        let mut document = streamed_request_document(
            "3.2.0",
            json!({ "multipart/mixed": { "itemSchema": { "$ref": "#/components/schemas/ReadableStream" } } }),
        );
        document["components"] = json!({ "schemas": { "ReadableStream": { "type": "string" } } });
        let (files, diagnostics) = emit_validated_files(&document, true, false);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let content = operation_file(&files, "send");
        assert!(
            content.contains(
                "import type { ReadableStream } from \"../../types/components/readablestream.js\";\n"
            ),
            "{content}"
        );
        assert!(
            content.contains("  body: AsyncIterable<ReadableStream> | Iterable<ReadableStream>;\n"),
            "{content}"
        );
    }

    #[test]
    fn an_item_schema_on_a_3_1_multipart_request_is_ignored_and_the_body_stays_bytes() {
        // `itemSchema` is OpenAPI 3.2 (§4.14.3.1.1); a 3.1 multipart body other than form data is the caller's bytes, as without it.
        let document = streamed_request_document(
            "3.1.0",
            json!({ "multipart/mixed": { "itemSchema": { "type": "string" } } }),
        );
        let (files, diagnostics) = emit_validated_files(&document, true, false);
        let reported = diagnostics
            .iter()
            .map(|diagnostic| {
                (
                    diagnostic.code,
                    diagnostic.json_pointer.as_deref().unwrap_or_default(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            reported,
            [
                (
                    "OASTS2201",
                    "/paths/~1images/post/requestBody/content/multipart~1mixed/itemSchema"
                ),
                // As without `itemSchema`: a 3.1 multipart body has no object schema to name its parts by.
                (
                    "OASTS5113",
                    "/paths/~1images/post/requestBody/content/multipart~1mixed"
                )
            ]
        );
        let content = operation_file(&files, "send");
        assert!(
            content.contains("export type SendInput = {\n  body: Uint8Array;\n};"),
            "{content}"
        );
        assert!(
            content.contains("  body: binaryBody(\"multipart/mixed\"),\n"),
            "{content}"
        );
        assert!(!runtime_file(&files, "serialize.ts").contains("encodeMultipartStream"));
    }

    #[test]
    fn a_checked_multipart_stream_beside_a_json_data_event_stream_names_its_envelope_per_media() {
        // The types artifact names an event stream's envelope over the response's checked media, as the validators name its check, so a multipart stream counts there only where its parts are checked.
        let response = |part: Value| {
            json!({ "200": { "description": "ok", "content": {
                "text/event-stream": { "itemSchema": { "type": "object", "properties": {
                    "data": { "type": "string", "contentMediaType": "application/json", "contentSchema": { "type": "integer" } }
                } } },
                "multipart/mixed": part
            } } })
        };
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/bytes": { "get": {
                    "operationId": "bytes",
                    "responses": response(json!({
                        "itemSchema": { "$comment": "an image" },
                        "itemEncoding": { "contentType": "image/png" }
                    }))
                } },
                "/text": { "get": {
                    "operationId": "text",
                    "responses": response(json!({ "itemSchema": { "type": "string" } }))
                } }
            }
        });
        let (files, diagnostics) = emit_validated_files(&document, true, true);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        for (operation, envelope) in [
            ("bytes", "BytesResponse200Envelope"),
            ("text", "TextResponse200TextEventStreamEnvelope"),
        ] {
            let types = generated_file(&files, &format!("types/operations/{operation}.ts"));
            assert!(
                types.contains(&format!("export type {envelope} = {{")),
                "{types}"
            );
            let validators =
                generated_file(&files, &format!("validators/operations/{operation}.ts"));
            assert!(
                validators.contains(&format!("export function validate{envelope}(")),
                "{validators}"
            );
        }
    }

    #[test]
    fn an_unconstrained_form_data_stream_item_is_a_part_the_server_names() {
        // OAS 3.2 §4.14.5.3: an item schema that constrains nothing names no property, so each part keeps the name its Content-Disposition gives it, as an unconstrained rest item does.
        let document = positional_response_document(
            json!({ "multipart/form-data": { "itemSchema": {} } }),
            json!({}),
        );
        let (files, diagnostics) = emit_validated_files(&document, true, true);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let content = operation_file(&files, "read");
        assert_eq!(
            read_data_type(&content),
            "AsyncIterable<{ [name: string]: unknown }>"
        );
        assert!(
            content.contains(
                r#"{ multipartStream: decodeMultipartStream, plan: { slot: { naming: { kind: "caller" }, payload: "wire" }, limit: 67108864 }, onItem: null }"#
            ),
            "{content}"
        );
    }

    #[test]
    fn a_streamed_part_is_checked_only_where_its_default_media_is_text() {
        // OAS 3.2 §4.15.1.1: with no Encoding Object `contentType`, a part with no `type` or a string with `contentEncoding` defaults to `application/octet-stream`, bytes the item schema does not describe, while any other string defaults to `text/plain`, `contentMediaType` or not.
        let check = |item: Value| {
            let document = positional_response_document(
                json!({ "multipart/mixed": { "itemSchema": item } }),
                json!({}),
            );
            let content = emit_validated_operation(document, "read", true, true);
            content.contains("onItem: checkReadResponse200Part }")
        };
        assert!(!check(json!({ "$comment": "raw bytes" })));
        assert!(!check(
            json!({ "type": "string", "contentEncoding": "base64" })
        ));
        assert!(check(
            json!({ "type": "string", "contentMediaType": "image/png" })
        ));
        assert!(check(json!({ "type": "string" })));
    }

    #[test]
    fn a_styled_form_data_stream_part_is_checked_by_its_value_rather_than_its_ignored_content_type()
    {
        // OAS 3.2 §4.8.15.1: `style` makes the part RFC 6570 text, so its `contentType` is ignored and the part is text the item schema describes.
        let document = positional_response_document(
            json!({ "multipart/form-data": {
                "itemSchema": { "type": "object", "properties": { "note": { "type": "string" } } },
                "itemEncoding": { "contentType": "image/png", "style": "form" }
            } }),
            json!({}),
        );
        let content = emit_validated_operation(document, "read", true, true);
        assert!(
            content.contains(
                r#"{ multipartStream: decodeMultipartStream, plan: { slot: { naming: { kind: "named", name: "note" }, payload: "text" }, limit: 67108864 }, onItem: checkReadResponse200Part }"#
            ),
            "{content}"
        );
    }

    #[test]
    fn a_referenced_multipart_stream_item_imports_nothing_into_the_types_artifact() {
        // The types artifact renders a streamed request body as `unknown` and a streamed response as `AsyncIterable<unknown>`, so the item's component is never named there.
        let item = || json!({ "multipart/mixed": { "itemSchema": { "$ref": "#/components/schemas/Note" } } });
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "components": { "schemas": { "Note": { "type": "string" } } },
            "paths": {
                "/send": { "post": {
                    "operationId": "send",
                    "requestBody": { "required": true, "content": item() },
                    "responses": { "204": { "description": "ok" } }
                } },
                "/read": { "get": {
                    "operationId": "read",
                    "responses": { "200": { "description": "ok", "content": item() } }
                } }
            }
        });
        let (files, diagnostics) = emit_validated_files(&document, true, true);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        for operation in ["send", "read"] {
            let types = generated_file(&files, &format!("types/operations/{operation}.ts"));
            assert!(!types.contains("import"), "{types}");
        }
    }

    #[test]
    fn an_item_schema_on_a_3_1_multipart_response_is_ignored_and_the_body_decodes_whole() {
        // `itemSchema` is OpenAPI 3.2 (§4.14.3.1.1); a 3.1 document keeps decoding the body by its `schema`.
        let mut document = positional_response_document(
            json!({ "multipart/form-data": {
                "schema": { "type": "object", "properties": { "note": { "type": "string" } } },
                "itemSchema": { "type": "object", "properties": { "note": { "type": "string" } } }
            } }),
            json!({}),
        );
        document["openapi"] = json!("3.1.0");
        let (files, diagnostics) = emit_validated_files(&document, true, false);
        let reported = diagnostics
            .iter()
            .map(|diagnostic| {
                (
                    diagnostic.code,
                    diagnostic.severity,
                    diagnostic.json_pointer.as_deref().unwrap_or_default(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            reported,
            [(
                "OASTS2201",
                Severity::Warning,
                "/paths/~1read/get/responses/200/content/multipart~1form-data/itemSchema"
            )]
        );
        let content = operation_file(&files, "read");
        assert!(
            content.contains(
                r#"media: [["multipart/form-data", { decode: decodeMultipartResponse, plan: { parts: [{ name: "note", payload: "text", repeated: false }], additional: { payload: "wire", repeated: false } } }]]"#
            ),
            "{content}"
        );
        assert!(!content.contains("AsyncIterable"), "{content}");
        assert!(!runtime_file(&files, "serialize.ts").contains("decodeMultipartStream"));
    }

    #[test]
    fn a_schemaless_multipart_response_decodes_to_an_array_of_unknown_parts() {
        let bare = emit_validated_operation(
            positional_response_document(json!({ "multipart/mixed": {} }), json!({})),
            "read",
            true,
            false,
        );
        assert_eq!(read_data_type(&bare), "unknown[]");
        assert!(
            bare.contains(r#"{ decodeParts: decodePositionalMultipartResponse, plan: { prefix: [], rest: { naming: { kind: "unnamed" }, payload: "wire" }, required: 0 } }"#),
            "{bare}"
        );
        assert!(
            bare.contains(" * - response 200 multipart/mixed: the parts decode in order into the array, part i as item i, with no Content-Disposition read. A part typed unknown decodes by its own Content-Type and is never split further, so a nested multipart part decodes to its raw bytes.\n"),
            "{bare}"
        );
        let described = emit_validated_operation(
            positional_response_document(
                json!({ "multipart/mixed": { "schema": {}, "prefixEncoding": [{}, {}] } }),
                json!({}),
            ),
            "read",
            true,
            false,
        );
        assert_eq!(
            read_data_type(&described),
            "[unknown?, unknown?, ...unknown[]]"
        );
    }

    #[test]
    fn a_positional_response_part_with_declared_headers_decodes_to_a_body_and_its_headers() {
        // `readTail`: an HTML page with a required Content-Location and an optional revision, then any number of `Meta` parts; the header schemas render nothing, since a header arrives as a string.
        let document = positional_response_document(
            json!({ "multipart/related": {
                "schema": {
                    "type": "array",
                    "prefixItems": [{ "type": "string" }],
                    "items": { "$ref": "#/components/schemas/Meta" }
                },
                "prefixEncoding": [{
                    "contentType": "text/html",
                    "headers": {
                        "Content-Location": { "required": true, "schema": { "$ref": "#/components/schemas/Location" } },
                        "X-Revision": { "schema": { "type": "integer" } }
                    }
                }]
            } }),
            json!({ "schemas": {
                "Meta": { "type": "object", "properties": { "title": { "type": "string" } } },
                "Location": { "type": "string", "format": "uri" }
            } }),
        );
        let content = emit_validated_operation(document, "read", true, false);
        assert_eq!(
            read_data_type(&content),
            r#"[{ body: string; headers: { "Content-Location": string; "X-Revision"?: string } }, ...Meta[]]"#
        );
        assert!(
            content.contains(r#"plan: { prefix: [{ naming: { kind: "unnamed" }, payload: "text", headers: [{ name: "Content-Location", required: true }, { name: "X-Revision", required: false }] }], rest: { naming: { kind: "unnamed" }, payload: "json" }, required: 1 }"#),
            "{content}"
        );
        assert!(
            content.contains("import type { Meta } from \"../../types/components/meta.js\";"),
            "{content}"
        );
        assert!(!content.contains("components/location.js"), "{content}");
        assert!(
            content.contains(" * - response 200 multipart/related: the parts decode in order into the array, part i as item i, with no Content-Disposition read. A response with fewer parts than the 1 its schema requires fails to decode. A part whose Encoding Object declares headers decodes to an object of its body and those headers, as the raw strings received; a missing required header fails the decode.\n"),
            "{content}"
        );
    }

    #[test]
    fn a_positional_response_part_mixing_text_and_byte_media_decodes_to_the_union_of_its_media() {
        // Past the prefix, a part constraining nothing whose media mix text and bytes decodes to a string or bytes; a JSON media adds the value its schema types, here a component that constrains nothing.
        let document = positional_response_document(
            json!({ "multipart/mixed": {
                "schema": {
                    "type": "array",
                    "prefixItems": [
                        { "$ref": "#/components/schemas/Anything" },
                        { "type": "object", "properties": {
                            "pages": { "type": "array", "items": {} },
                            "notes": { "type": "array", "items": { "$ref": "#/components/schemas/Anything" } }
                        } }
                    ],
                    "items": {}
                },
                "prefixEncoding": [
                    { "contentType": "application/json, image/png" },
                    { "contentType": "multipart/form-data", "encoding": {
                        "pages": { "contentType": "text/html, image/png" },
                        "notes": { "contentType": "application/json, image/png" }
                    } }
                ],
                "itemEncoding": { "contentType": "text/css, text/javascript, image/*" }
            } }),
            json!({ "schemas": { "Anything": { "description": "Any value" } } }),
        );
        let content = emit_validated_operation(document, "read", true, false);
        // A nested form-data property repeated by name repeats the union, a JSON media decoding one item of its array.
        assert_eq!(
            read_data_type(&content),
            "[Anything | Uint8Array, {\n    pages?: (string | Uint8Array)[];\n    notes?: (Anything | Uint8Array)[];\n    [key: string]: unknown;\n  }, ...(string | Uint8Array)[]]"
        );
        assert!(
            content.contains(r#"plan: { prefix: [{ naming: { kind: "unnamed" }, payload: "selected", admitted: ["application/json", "image/png"], payloads: ["json", "binary"] }, "#),
            "{content}"
        );
        assert!(
            content.contains(r#"], rest: { naming: { kind: "unnamed" }, payload: "selected", admitted: ["text/css", "text/javascript", "image/*"], payloads: ["text", "text", "binary"] }, required: 2 }"#),
            "{content}"
        );
        assert!(
            content
                .contains("import type { Anything } from \"../../types/components/anything.js\";"),
            "{content}"
        );
        assert!(
            content.contains(" A part whose media mix text and bytes decodes under the declared media its Content-Type matches, a text media to a string and a byte media to Uint8Array, and one matching none of them to its raw bytes as Uint8Array.\n"),
            "{content}"
        );
    }

    #[test]
    fn a_positional_response_part_mixing_text_and_byte_media_imports_nothing_it_does_not_name() {
        let document = positional_response_document(
            json!({ "multipart/mixed": {
                "schema": { "type": "array", "prefixItems": [{ "$ref": "#/components/schemas/Anything" }] },
                "prefixEncoding": [{ "contentType": "text/plain, image/png" }]
            } }),
            json!({ "schemas": { "Anything": { "description": "Any value" } } }),
        );
        let content = emit_validated_operation(document, "read", true, false);
        assert_eq!(
            read_data_type(&content),
            "[string | Uint8Array, ...unknown[]]"
        );
        assert!(!content.contains("components/anything.js"), "{content}");
    }

    #[test]
    fn a_closed_positional_response_has_no_rest_and_parenthesizes_optional_unions() {
        let document = positional_response_document(
            json!({ "multipart/mixed": {
                "schema": {
                    "type": "array",
                    "prefixItems": [{ "type": "string" }],
                    "items": false
                },
                "prefixEncoding": [{}, {}]
            } }),
            json!({}),
        );
        let closed = emit_validated_operation(document, "read", true, false);
        assert_eq!(read_data_type(&closed), "[string]");
        assert!(
            closed.contains(r#"plan: { prefix: [{ naming: { kind: "unnamed" }, payload: "text" }], rest: null, required: 1 }"#),
            "{closed}"
        );
        assert!(
            closed.contains(" * - response 200 multipart/mixed: the parts decode in order into the array, part i as item i, with no Content-Disposition read. A response with fewer parts than the 1 its schema requires, or more than the 1 it admits, fails to decode.\n"),
            "{closed}"
        );
        let unions = emit_validated_operation(
            positional_response_document(
                json!({ "multipart/mixed": {
                    "schema": {
                        "type": "array",
                        "prefixItems": [{ "type": "string" }],
                        "items": { "type": ["string", "null"] }
                    },
                    "prefixEncoding": [{}, {}]
                } }),
                json!({}),
            ),
            "read",
            true,
            false,
        );
        // A nullable text slot decodes without `null`, parenthesized before its suffix.
        assert_eq!(
            read_data_type(&unions),
            "[string, (NonNullable<string | null>)?, ...(NonNullable<string | null>)[]]"
        );
    }

    #[test]
    fn a_component_named_like_the_positional_response_decoder_is_imported_under_an_alias() {
        let temp = tempfile::tempdir().expect("tempdir");
        let document = positional_response_document(
            json!({ "multipart/mixed": { "schema": { "type": "array", "items": { "$ref": "#/components/schemas/Thing" } } } }),
            json!({ "schemas": { "Thing": { "type": "object", "properties": { "a": { "type": "string" } } } } }),
        );
        fs::write(
            temp.path().join("openapi.json"),
            serde_json::to_vec_pretty(&document).expect("document JSON"),
        )
        .expect("document");
        let config = json!({
            "schemaVersion": 1,
            "input": { "path": "openapi.json" },
            "output": "generated",
            "artifacts": { "types": true, "client": true },
            "client": { "authEnforcement": "types", "baseUrl": { "source": "runtime" } },
            "naming": { "overrides": { "schemas": { "Thing": "decodePositionalMultipartResponse" } } },
            "validation": { "engine": "off", "unchecked": "allow" }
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
        let client = build_client_model(&analyzed, &config, &mut sink);
        let mut registrar = Registrar::new(&mut sink);
        let model = EmissionModel::new(&analyzed, &config, "digest".to_owned(), &mut registrar);
        let files = emit_client_from_model(&model, &mut registrar, &client);
        drop(model);
        assert_eq!(sink.into_sorted_vec(), Vec::<Diagnostic>::new());
        let content = operation_file(&files, "read");
        assert!(
            content.contains("import type { decodePositionalMultipartResponse as decodePositionalMultipartResponseBody } from \"../../types/components/decodepositionalmultipartresponse.js\";"),
            "{content}"
        );
        assert_eq!(
            read_data_type(&content),
            "decodePositionalMultipartResponseBody[]"
        );
    }

    #[test]
    fn an_array_modelled_form_data_response_decodes_to_a_tuple_of_one_member_objects() {
        // `readForm`: a metadata component, an image that `{}` with a byte-only contentType makes bytes, then any number of notes.
        let named = emit_validated_operation(
            positional_response_document(
                json!({ "multipart/form-data": {
                    "schema": {
                        "type": "array",
                        "prefixItems": [
                            { "type": "object", "properties": { "meta": { "$ref": "#/components/schemas/Meta" } } },
                            { "type": "object", "properties": { "file": {} } }
                        ],
                        "items": { "type": "object", "properties": { "note": { "type": "string" } } }
                    },
                    "prefixEncoding": [{}, { "contentType": "image/png" }]
                } }),
                json!({ "schemas": { "Meta": { "type": "object", "properties": { "title": { "type": "string" } } } } }),
            ),
            "read",
            true,
            false,
        );
        assert_eq!(
            read_data_type(&named),
            "[{ meta: Meta }, { file: Uint8Array }, ...{ note: string }[]]"
        );
        assert!(
            named.contains(r#"plan: { prefix: [{ naming: { kind: "named", name: "meta" }, payload: "json" }, { naming: { kind: "named", name: "file" }, payload: "binary" }], rest: { naming: { kind: "named", name: "note" }, payload: "text" }, required: 2 }"#),
            "{named}"
        );
        assert!(
            named.contains(" * - response 200 multipart/form-data: the parts decode in order into the array, part i as item i, each to a one-member object keyed by its Content-Disposition name, which must be the property name wherever its item schema declares one. A response with fewer parts than the 2 its schema requires fails to decode. A binary part decodes to Uint8Array.\n"),
            "{named}"
        );
        // The generic name/value pair, then parts named by the caller's server, each decoded by its own Content-Type.
        let caller = emit_validated_operation(
            positional_response_document(
                json!({ "multipart/form-data": { "schema": {
                    "type": "array",
                    "prefixItems": [{
                        "type": "object",
                        "additionalProperties": { "type": "object", "properties": { "n": { "type": "integer" } } },
                        "maxProperties": 1
                    }]
                } } }),
                json!({}),
            ),
            "read",
            true,
            false,
        );
        assert_eq!(
            read_data_type(&caller),
            "[{ [name: string]: {\n    n?: number;\n  } }, ...{ [name: string]: unknown }[]]"
        );
        assert!(
            caller.contains(r#"plan: { prefix: [{ naming: { kind: "caller" }, payload: "json" }], rest: { naming: { kind: "caller" }, payload: "wire" }, required: 1 }"#),
            "{caller}"
        );
    }

    #[test]
    fn array_modelled_form_data_response_whose_item_names_no_part_keeps_its_object_decoding() {
        // Recorded from the client built at the commit before array-modelled form-data responses: such a response decoded as an object by part name, and only the warning is new.
        let document = positional_response_document(
            json!({ "multipart/form-data": { "schema": {
                "type": "array",
                "prefixItems": [
                    { "type": "object", "properties": { "a": { "type": "string" } } },
                    { "type": "object", "properties": { "b": { "type": "string" }, "c": { "type": "string" } } }
                ]
            } } }),
            json!({}),
        );
        let (files, diagnostics) = emit_validated_files(&document, true, false);
        let codes = diagnostics
            .iter()
            .map(|diagnostic| diagnostic.code)
            .collect::<Vec<_>>();
        assert_eq!(codes, ["OASTS5207"]);
        let content = operation_file(&files, "read");
        assert_eq!(
            read_data_type(&content),
            "{\n    [key: string]: unknown;\n  }"
        );
        assert!(
            content.contains(r#"media: [["multipart/form-data", { decode: decodeMultipartResponse, plan: { parts: [], additional: { payload: "wire", repeated: false } } }]]"#),
            "{content}"
        );
        assert!(
            content.contains(
                "import { decodeMultipartResponse } from \"../../runtime/serialize.js\";\n"
            ),
            "{content}"
        );
        assert!(
            content.contains(" * - response 200 multipart/form-data: each part maps to the property named by its Content-Disposition name. A part naming no declared property is kept; a declared property with no part is absent; a repeated name is collected into an array property and rejected for any other property; a binary part decodes to Uint8Array. Part filenames and per-part headers are not surfaced.\n"),
            "{content}"
        );
    }

    /// OAS 3.2 §4.15.4.10, with its XML part's schema a string: a JSON array, then a nested multipart/mixed of XML, plain text and a PNG image.
    fn bundle_media() -> Value {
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
        } })
    }

    #[test]
    fn a_nested_multipart_request_part_takes_and_sends_its_own_parts() {
        let content = emit_validated_operation(
            positional_document(bundle_media(), json!({})),
            "upload",
            true,
            false,
        );
        assert!(
            content.contains("  body: [unknown[], [string, string, Blob | File]];\n"),
            "{content}"
        );
        assert!(
            content.contains(
                r#"  body: positionalMultipartBody({
    prefix: [
      { naming: { kind: "unnamed" }, payload: "json", contentType: { kind: "fixed", value: "application/json" }, wrapper: false },
      { naming: { kind: "unnamed" }, payload: "multipart", contentType: { kind: "fixed", value: "multipart/mixed" }, wrapper: false, nested: { prefix: [{ naming: { kind: "unnamed" }, payload: "text", contentType: { kind: "fixed", value: "application/xml" }, wrapper: false }, { naming: { kind: "unnamed" }, payload: "text", contentType: { kind: "fixed", value: "text/plain" }, wrapper: false }, { naming: { kind: "unnamed" }, payload: "binary", contentType: { kind: "fixed", value: "image/png" }, wrapper: false }], rest: null, required: 3 } },
    ],
    rest: null,
    required: 2,
  }, "multipart/mixed"),"#
            ),
            "{content}"
        );
    }

    #[test]
    fn a_nested_multipart_response_part_decodes_to_its_own_parts() {
        let content = emit_validated_operation(
            positional_response_document(bundle_media(), json!({})),
            "read",
            true,
            false,
        );
        // `prefixItems` alone leaves later parts open on a response, at both levels, and the image is bytes.
        assert_eq!(
            read_data_type(&content),
            "[unknown[], [string, string, Uint8Array, ...unknown[]], ...unknown[]]"
        );
        assert!(
            content.contains(
                r#"media: [["multipart/mixed", { decodeParts: decodePositionalMultipartResponse, plan: { prefix: [{ naming: { kind: "unnamed" }, payload: "json" }, { naming: { kind: "unnamed" }, payload: "multipart", nested: { prefix: [{ naming: { kind: "unnamed" }, payload: "text" }, { naming: { kind: "unnamed" }, payload: "text" }, { naming: { kind: "unnamed" }, payload: "binary" }], rest: { naming: { kind: "unnamed" }, payload: "wire" }, required: 3 } }], rest: { naming: { kind: "unnamed" }, payload: "wire" }, required: 2 } }]]"#
            ),
            "{content}"
        );
    }

    #[test]
    fn a_nested_part_of_form_data_or_by_name_takes_its_own_parts() {
        let meta = json!({ "schemas": { "Meta": { "type": "object", "properties": { "id": { "type": "integer" } } } } });
        let bundles = json!({ "multipart/form-data": {
            "schema": { "type": "object", "properties": {
                "bundles": { "type": "array", "items": { "type": "array", "prefixItems": [
                    { "$ref": "#/components/schemas/Meta" }, { "type": "string" }
                ] } }
            } },
            "encoding": { "bundles": { "contentType": "multipart/mixed", "prefixEncoding": [{}, { "contentType": "text/plain" }], "itemEncoding": {} } }
        } });
        let request = emit_validated_operation(
            positional_document(bundles.clone(), meta.clone()),
            "upload",
            true,
            false,
        );
        // Each item of the repeated property is one nested part, whose `itemEncoding` opens a rest of uploads, and the nested part's component is imported for its slot.
        assert!(
            request.contains(
                "  body: {\n    bundles?: ([Meta, string, ...(Blob | File)[]])[];\n  };\n"
            ),
            "{request}"
        );
        assert!(
            request.contains(
                r#"    { name: "bundles", required: false, repeated: true, wrapper: false, payload: "multipart", contentType: { kind: "fixed", value: "multipart/mixed" }, filename: false, nested: { prefix: [{ naming: { kind: "unnamed" }, payload: "json", contentType: { kind: "fixed", value: "application/json" }, wrapper: false }, { naming: { kind: "unnamed" }, payload: "text", contentType: { kind: "fixed", value: "text/plain" }, wrapper: false }], rest: { naming: { kind: "unnamed" }, payload: "binary", contentType: { kind: "fixed", value: "application/octet-stream" }, wrapper: false }, required: 2 } },
"#
            ),
            "{request}"
        );
        assert!(
            request.contains("import type { Meta } from \"../../types/components/meta.js\";"),
            "{request}"
        );
        // Its value carries its own parts' uploads and wrappers, so it is not checked against its schema yet.
        assert!(
            !request.contains("validateUploadRequestBodyBundles"),
            "{request}"
        );
        let response = emit_validated_operation(
            positional_response_document(bundles, meta),
            "read",
            true,
            false,
        );
        assert_eq!(
            read_data_type(&response),
            "{\n    bundles?: ([Meta, string, ...unknown[]])[];\n    [key: string]: unknown;\n  }"
        );
        assert!(
            response.contains(
                r#"plan: { parts: [{ name: "bundles", payload: "multipart", nested: { prefix: [{ naming: { kind: "unnamed" }, payload: "json" }, { naming: { kind: "unnamed" }, payload: "text" }], rest: { naming: { kind: "unnamed" }, payload: "wire" }, required: 2 }, repeated: true }], additional: { payload: "wire", repeated: false } }"#
            ),
            "{response}"
        );
        assert!(
            response.contains("import type { Meta } from \"../../types/components/meta.js\";"),
            "{response}"
        );
        // An object value nested under multipart/form-data is a part per property.
        let form = json!({ "multipart/mixed": {
            "schema": { "type": "array", "prefixItems": [
                { "type": "object", "required": ["a"], "properties": { "a": { "type": "string" }, "b": { "type": "string" } } }
            ], "items": false },
            "prefixEncoding": [{ "contentType": "multipart/form-data", "encoding": { "b": { "contentType": "text/csv" } } }]
        } });
        let request = emit_validated_operation(
            positional_document(form.clone(), json!({})),
            "upload",
            true,
            false,
        );
        assert!(
            request.contains("  body: [{\n    a: string;\n    b?: string;\n  }];\n"),
            "{request}"
        );
        assert!(
            request.contains(
                r#"      { naming: { kind: "unnamed" }, payload: "multipart", contentType: { kind: "fixed", value: "multipart/form-data" }, wrapper: false, nested: [{ name: "a", required: true, repeated: false, wrapper: false, payload: "text", contentType: { kind: "fixed", value: "text/plain" }, filename: false }, { name: "b", required: false, repeated: false, wrapper: false, payload: "text", contentType: { kind: "fixed", value: "text/csv" }, filename: false }] },
"#
            ),
            "{request}"
        );
        let response = emit_validated_operation(
            positional_response_document(form, json!({})),
            "read",
            true,
            false,
        );
        assert_eq!(
            read_data_type(&response),
            "[{\n    a: string;\n    b?: string;\n    [key: string]: unknown;\n  }]"
        );
        assert!(
            response.contains(
                r#"plan: { prefix: [{ naming: { kind: "unnamed" }, payload: "multipart", nested: { parts: [{ name: "a", payload: "text", repeated: false }, { name: "b", payload: "text", repeated: false }], additional: { payload: "wire", repeated: false } } }], rest: null, required: 1 }"#
            ),
            "{response}"
        );
    }

    #[test]
    fn a_binary_upload_under_a_multipart_content_type_stays_the_callers_bytes() {
        let document = positional_document(
            json!({ "multipart/form-data": {
                "schema": { "type": "object", "properties": { "upload": { "type": "string", "format": "binary" } } },
                "encoding": { "upload": { "contentType": "multipart/mixed", "prefixEncoding": [{}] } }
            } }),
            json!({}),
        );
        let (files, diagnostics) = emit_validated_files(&document, true, false);
        let content = operation_file(&files, "upload");
        // Its nesting is ignored, so the caller frames the multipart body and names its boundary.
        assert!(
            content.contains(
                "    upload?: { body: Blob | File; contentType: `multipart/mixed; boundary=${string}`; filename?: string };\n"
            ),
            "{content}"
        );
        assert!(
            content.contains(
                r#"    { name: "upload", required: false, repeated: false, wrapper: true, payload: "binary", contentType: { kind: "selected", admitted: ["multipart/mixed"], callerBoundary: [true] }, payloads: ["binary"], filename: true },
"#
            ),
            "{content}"
        );
        assert_eq!(
            diagnostics
                .iter()
                .map(|diagnostic| (diagnostic.code, diagnostic.message.as_str()))
                .collect::<Vec<_>>(),
            vec![(
                "OASTS5116",
                "nested prefixEncoding on multipart part 'upload' is ignored: the part is a binary upload, so it is sent as the caller's bytes, not nested"
            )]
        );
    }

    #[test]
    fn a_form_data_field_declaring_multipart_mixed_before_3_2_is_planned_as_before() {
        // Recorded from the compiler before nested multipart existed.
        let document = json!({
            "openapi": "3.1.1",
            "info": { "title": "t", "version": "1" },
            "paths": { "/upload": { "post": {
                "operationId": "upload",
                "requestBody": { "required": true, "content": { "multipart/form-data": {
                    "schema": { "type": "object", "properties": {
                        "tuple": { "type": "array", "prefixItems": [{ "type": "string" }] }
                    } },
                    "encoding": { "tuple": { "contentType": "multipart/mixed" } }
                } } },
                "responses": { "204": { "description": "ok" } }
            } } }
        });
        let content = emit_validated_operation(document, "upload", true, false);
        assert!(
            content.contains("    tuple?: [string, ...unknown[]];\n"),
            "{content}"
        );
        assert!(
            content.contains(
                r#"    { name: "tuple", required: false, repeated: false, wrapper: false, payload: "json", contentType: { kind: "fixed", value: "multipart/mixed" }, filename: false },
"#
            ),
            "{content}"
        );
    }

    fn scalar_part_response_document(version: &str, schema: Value) -> Value {
        json!({
            "openapi": version,
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/bundle": {
                    "get": {
                        "operationId": "getbundle",
                        "responses": {
                            "200": { "description": "ok", "content": { "multipart/form-data": schema } }
                        }
                    }
                }
            },
            "components": { "schemas": { "Count": { "type": "integer" } } }
        })
    }

    fn scalar_part_request_document(version: &str, media: &str, content: Value) -> Value {
        json!({
            "openapi": version,
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/upload": {
                    "post": {
                        "operationId": "upload",
                        "requestBody": { "required": true, "content": { media: content } },
                        "responses": { "204": { "description": "ok" } }
                    }
                }
            }
        })
    }

    /// A document of `version` sending and receiving `multipart/form-data` parts admitting an integer or boolean and an object or array, by name, with `Obj` an object schema; in OpenAPI 3.2 also a body by position and a part stream.
    fn by_value_part_document(version: &str) -> Value {
        let mixed =
            || json!({ "anyOf": [{ "type": "integer" }, { "$ref": "#/components/schemas/Obj" }] });
        let form = json!({ "multipart/form-data": {
            "schema": { "type": "object", "properties": {
                "mixed": mixed(),
                "csv": { "anyOf": [
                    { "type": "boolean" },
                    { "type": "array", "items": { "type": "integer" } }
                ] },
                "list": { "type": "array", "items": mixed() }
            } },
            "encoding": { "csv": { "contentType": "text/csv" } }
        } });
        let mut paths = json!({ "/send": { "post": {
            "operationId": "sendParts",
            "requestBody": { "required": true, "content": form.clone() },
            "responses": { "200": { "description": "ok", "content": form } }
        } } });
        if version == "3.2.0" {
            paths["/pos"] = json!({ "post": {
                "operationId": "sendPositional",
                "requestBody": { "required": true, "content": { "multipart/mixed": {
                    "schema": { "type": "array", "prefixItems": [mixed()], "items": false }
                } } },
                "responses": { "204": { "description": "ok" } }
            } });
            paths["/stream"] = json!({ "post": {
                "operationId": "streamParts",
                "requestBody": { "required": true, "content": { "multipart/mixed": { "itemSchema": mixed() } } },
                "responses": { "200": { "description": "ok", "content": { "multipart/mixed": { "itemSchema": mixed() } } } }
            } });
        }
        json!({
            "openapi": version,
            "info": { "title": "t", "version": "1" },
            "paths": paths,
            "components": { "schemas": {
                "Obj": { "type": "object", "properties": { "a": { "type": "integer" } } }
            } }
        })
    }

    #[test]
    fn a_request_part_admitting_only_objects_declared_as_text_is_described_as_json() {
        let obj = || json!({ "$ref": "#/components/schemas/Obj" });
        let form = |encoding: Value| {
            json!({ "multipart/form-data": {
                "schema": { "type": "object", "properties": {
                    "meta": obj(),
                    "left": obj(),
                    "tags": { "type": "array", "items": obj() }
                } },
                "encoding": encoding
            } })
        };
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/send": { "post": {
                    "operationId": "sendParts",
                    "requestBody": { "required": true, "content": form(json!({
                        "meta": { "contentType": "text/plain" },
                        "left": { "contentType": "text/plain, application/json, application/xml" },
                        "tags": { "contentType": "text/plain" }
                    })) },
                    "responses": { "200": { "description": "ok", "content": form(json!({
                        "meta": { "contentType": "text/plain" }
                    })) } }
                } },
                "/pos": { "post": {
                    "operationId": "sendPositional",
                    "requestBody": { "required": true, "content": { "multipart/mixed": {
                        "schema": { "type": "array", "prefixItems": [
                            { "type": "array", "items": obj() }
                        ], "items": false },
                        "prefixEncoding": [{ "contentType": "text/plain" }]
                    } } },
                    "responses": { "204": { "description": "ok" } }
                } }
            },
            "components": { "schemas": {
                "Obj": { "type": "object", "properties": { "a": { "type": "integer" } } }
            } }
        });
        let (files, diagnostics) = emit_files_with_types(document, false, json!({}));
        assert_eq!(
            diagnostics
                .iter()
                .map(|diagnostic| diagnostic.code)
                .collect::<Vec<_>>(),
            [
                "OASTS5114",
                "OASTS5122",
                "OASTS5122",
                "OASTS5122",
                "OASTS5122"
            ]
        );
        let send = operation_file(&files, "sendparts");
        for expected in [
            "export type SendPartsInput = {\n  body: {\n    meta?: Obj;\n    left?: { body: Obj; contentType: \"application/json\" | \"application/xml\" };\n    tags?: Obj[];\n  };\n};",
            "  body: multipartBody([\n    { name: \"meta\", required: false, repeated: false, wrapper: false, payload: \"json\", contentType: { kind: \"fixed\", value: \"application/json\" }, filename: false },\n    { name: \"left\", required: false, repeated: false, wrapper: true, payload: \"json\", contentType: { kind: \"selected\", admitted: [\"application/json\", \"application/xml\"] }, payloads: [\"json\", \"json\"], filename: false },\n    { name: \"tags\", required: false, repeated: true, wrapper: false, payload: \"json\", contentType: { kind: \"fixed\", value: \"application/json\" }, filename: false },\n  ]),",
            "plan: { parts: [{ name: \"meta\", payload: \"json\", repeated: false }, { name: \"left\", payload: \"json\", repeated: false }, { name: \"tags\", payload: \"json\", repeated: true }], additional: { payload: \"wire\", repeated: false } }",
        ] {
            assert!(send.contains(expected), "{expected}\n{send}");
        }
        let positional = operation_file(&files, "sendpositional");
        for expected in [
            "  body: [Obj[]];",
            "prefix: [\n      { naming: { kind: \"unnamed\" }, payload: \"json\", contentType: { kind: \"fixed\", value: \"application/json\" }, wrapper: false },\n    ],",
        ] {
            assert!(positional.contains(expected), "{expected}\n{positional}");
        }
    }

    #[test]
    fn a_listed_part_admitting_a_scalar_and_an_object_types_each_media_by_the_values_it_carries() {
        let mixed =
            || json!({ "anyOf": [{ "type": "integer" }, { "$ref": "#/components/schemas/Obj" }] });
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/send": { "post": {
                    "operationId": "sendParts",
                    "requestBody": { "required": true, "content": { "multipart/form-data": {
                        "schema": { "type": "object", "properties": {
                            "withJson": mixed(),
                            "texts": mixed(),
                            "range": mixed(),
                            "list": { "type": "array", "items": mixed() },
                            "shadowed": { "anyOf": [{ "type": "boolean" }, { "$ref": "#/components/schemas/Exclude" }] }
                        } },
                        "encoding": {
                            "withJson": { "contentType": "text/plain, application/json" },
                            "texts": { "contentType": "text/plain, text/csv" },
                            "range": { "contentType": "text/*" },
                            "list": { "contentType": "text/plain, application/json" },
                            "shadowed": { "contentType": "text/plain, application/json" }
                        }
                    } } },
                    "responses": { "204": { "description": "ok" } }
                } },
                "/pos": { "post": {
                    "operationId": "sendPositional",
                    "requestBody": { "required": true, "content": { "multipart/mixed": {
                        "schema": { "type": "array", "prefixItems": [mixed()], "items": false },
                        "prefixEncoding": [{ "contentType": "text/plain, text/csv" }]
                    } } },
                    "responses": { "204": { "description": "ok" } }
                } }
            },
            "components": { "schemas": {
                "Obj": { "type": "object", "properties": { "a": { "type": "integer" } } },
                "Exclude": { "type": "object", "properties": { "b": { "type": "string" } } }
            } }
        });
        let (files, diagnostics) = emit_files_with_types(document, false, json!({}));
        assert_eq!(
            diagnostics
                .iter()
                .map(|diagnostic| (diagnostic.code, diagnostic.message.as_str()))
                .collect::<Vec<_>>(),
            [
                (
                    "OASTS5122",
                    "multipart request part 'range' lists \"text/*\" in its contentType, but its schema also admits objects or arrays, which have no text form, so such a value is sent as application/json instead"
                ),
                (
                    "OASTS5122",
                    "multipart request part 'texts' lists \"text/plain\" in its contentType, but its schema also admits objects or arrays, which have no text form, so such a value is sent as application/json instead"
                ),
                (
                    "OASTS5122",
                    "multipart request part 0 lists \"text/plain\" in its contentType, but its schema also admits objects or arrays, which have no text form, so such a value is sent as application/json instead"
                ),
            ]
        );
        let send = operation_file(&files, "sendparts");
        for expected in [
            "import type { Exclude as ExcludeBody } from \"../../types/components/exclude.js\";",
            "export type SendPartsInput = {\n  body: {\n    withJson?: { body: Exclude<number | Obj, object>; contentType: \"text/plain\" } | { body: number | Obj; contentType: \"application/json\" };\n    texts?: { body: Exclude<number | Obj, object>; contentType: \"text/plain\" | \"text/csv\" } | { body: number | Obj; contentType: \"application/json\" };\n    range?: { body: Exclude<number | Obj, object>; contentType: string } | { body: number | Obj; contentType: \"application/json\" };\n    list?: ({ body: Exclude<number | Obj, object>; contentType: \"text/plain\" } | { body: number | Obj; contentType: \"application/json\" })[];\n    shadowed?: { body: Exclude<boolean | ExcludeBody, object>; contentType: \"text/plain\" } | { body: boolean | ExcludeBody; contentType: \"application/json\" };\n  };\n};",
            "    { name: \"texts\", required: false, repeated: false, wrapper: true, payload: \"text\", contentType: { kind: \"selected\", admitted: [\"text/plain\", \"text/csv\", \"application/json\"] }, payloads: [\"text\", \"text\", \"json\"], filename: false },\n    { name: \"range\", required: false, repeated: false, wrapper: true, payload: \"text\", contentType: { kind: \"selected\", admitted: [\"text/*\", \"application/json\"] }, payloads: [\"text\", \"json\"], filename: false },",
        ] {
            assert!(send.contains(expected), "{expected}\n{send}");
        }
        let positional = operation_file(&files, "sendpositional");
        for expected in [
            "  body: [{ body: Exclude<number | Obj, object>; contentType: \"text/plain\" | \"text/csv\" } | { body: number | Obj; contentType: \"application/json\" }];",
            "{ naming: { kind: \"unnamed\" }, payload: \"text\", contentType: { kind: \"selected\", admitted: [\"text/plain\", \"text/csv\", \"application/json\"] }, payloads: [\"text\", \"text\", \"json\"], wrapper: true }",
        ] {
            assert!(positional.contains(expected), "{expected}\n{positional}");
        }
    }

    #[test]
    fn a_part_admitting_a_scalar_and_an_object_is_described_by_its_value() {
        for version in ["3.0.4", "3.1.2", "3.2.0"] {
            let (files, diagnostics) =
                emit_files_with_types(by_value_part_document(version), false, json!({}));
            let mut expected = Vec::new();
            if version != "3.2.0" {
                expected.push((
                    "OASTS2201",
                    "response media type 'encoding' applies only from OpenAPI 3.2 and is ignored",
                ));
            }
            expected.push((
                "OASTS5122",
                "multipart request part 'csv' declares contentType \"text/csv\", but its schema also admits objects or arrays, which have no text form, so such a value is sent as application/json instead",
            ));
            assert_eq!(
                diagnostics
                    .iter()
                    .map(|diagnostic| (diagnostic.code, diagnostic.message.as_str()))
                    .collect::<Vec<_>>(),
                expected,
                "{version}"
            );
            let send = operation_file(&files, "sendparts");
            // Before OpenAPI 3.2 a response part's Encoding Object is not read, so its text media is `text/plain`.
            let response_csv = if version == "3.2.0" {
                "text/csv"
            } else {
                "text/plain"
            };
            for expected in [
                "export type SendPartsInput = {\n  body: {\n    mixed?: number | Obj;\n    csv?: boolean | number[];\n    list?: (number | Obj)[];\n  };\n};".to_owned(),
                "  body: multipartBody([\n    { name: \"mixed\", required: false, repeated: false, wrapper: false, payload: \"text\", contentType: { kind: \"by-value\", text: \"text/plain\", json: \"application/json\" }, filename: false },\n    { name: \"csv\", required: false, repeated: false, wrapper: false, payload: \"text\", contentType: { kind: \"by-value\", text: \"text/csv\", json: \"application/json\" }, filename: false },\n    { name: \"list\", required: false, repeated: true, wrapper: false, payload: \"text\", contentType: { kind: \"by-value\", text: \"text/plain\", json: \"application/json\" }, filename: false },\n  ]),".to_owned(),
                format!("plan: {{ parts: [{{ name: \"mixed\", payload: \"selected\", admitted: [\"text/plain\", \"application/json\"], payloads: [\"text\", \"json\"], scalar: \"number\", repeated: false }}, {{ name: \"csv\", payload: \"selected\", admitted: [\"{response_csv}\", \"application/json\"], payloads: [\"text\", \"json\"], scalar: \"boolean\", repeated: false }}, {{ name: \"list\", payload: \"selected\", admitted: [\"text/plain\", \"application/json\"], payloads: [\"text\", \"json\"], scalar: \"number\", repeated: true }}], additional: {{ payload: \"wire\", repeated: false }} }}"),
                "Promise<{ data: {\n    mixed?: number | Obj;\n    csv?: boolean | number[];\n    list?: (number | Obj)[];\n    [key: string]: unknown;\n  }; meta: ResponseMeta }>".to_owned(),
            ] {
                assert!(send.contains(&expected), "{version}: {expected}\n{send}");
            }
        }
        let (files, _) = emit_files_with_types(by_value_part_document("3.2.0"), false, json!({}));
        let positional = operation_file(&files, "sendpositional");
        assert!(
            positional.contains(
                "  body: [number | Obj];"
            ) && positional.contains(
                "prefix: [\n      { naming: { kind: \"unnamed\" }, payload: \"text\", contentType: { kind: \"by-value\", text: \"text/plain\", json: \"application/json\" }, wrapper: false },\n    ],"
            ),
            "{positional}"
        );
        let stream = operation_file(&files, "streamparts");
        for expected in [
            "  body: AsyncIterable<number | Obj> | Iterable<number | Obj>;",
            "body: multipartStreamBody(\"multipart/mixed\", { naming: { kind: \"unnamed\" }, payload: \"text\", contentType: { kind: \"by-value\", text: \"text/plain\", json: \"application/json\" }, wrapper: false }, encodeMultipartStream),",
            "plan: { slot: { naming: { kind: \"unnamed\" }, payload: \"selected\", admitted: [\"text/plain\", \"application/json\"], payloads: [\"text\", \"json\"], scalar: \"number\" }, limit: 67108864 }",
        ] {
            assert!(stream.contains(expected), "{expected}\n{stream}");
        }
    }

    #[test]
    fn scalar_part_kinds_name_the_scalars_a_named_response_part_admits() {
        let document = scalar_part_response_document(
            "3.1.0",
            json!({ "schema": {
                "type": "object",
                "properties": {
                    "count": { "type": "integer" },
                    "ratio": { "type": "number" },
                    "flag": { "type": "boolean" },
                    "referenced": { "$ref": "#/components/schemas/Count" },
                    "conjoined": { "allOf": [{ "type": "number" }, { "type": "integer" }] },
                    "level": { "type": "integer", "enum": [1, 2] },
                    "on": { "type": "boolean", "const": true },
                    "maybe": { "type": ["integer", "null"] },
                    "either": { "type": ["number", "boolean"] },
                    "oneOfEither": { "oneOf": [{ "type": "integer" }, { "type": "boolean" }] },
                    "counts": { "type": "array", "items": { "type": "integer" } },
                    "label": { "type": "string" },
                    "mixed": { "type": ["integer", "string"] },
                    "meta": { "type": "object", "properties": { "a": { "type": "integer" } } }
                },
                "additionalProperties": { "type": "boolean" }
            } }),
        );
        let (files, diagnostics) = emit_files_with_types(document, false, json!({}));
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let module = operation_file(&files, "getbundle");
        assert!(
            module.contains(
                "plan: { parts: [{ name: \"count\", payload: \"text\", scalar: \"number\", repeated: false }, { name: \"ratio\", payload: \"text\", scalar: \"number\", repeated: false }, { name: \"flag\", payload: \"text\", scalar: \"boolean\", repeated: false }, { name: \"referenced\", payload: \"text\", scalar: \"number\", repeated: false }, { name: \"conjoined\", payload: \"text\", scalar: \"number\", repeated: false }, { name: \"level\", payload: \"text\", scalar: \"number\", repeated: false }, { name: \"on\", payload: \"text\", scalar: \"boolean\", repeated: false }, { name: \"maybe\", payload: \"text\", scalar: \"number\", repeated: false }, { name: \"either\", payload: \"text\", scalar: \"number|boolean\", repeated: false }, { name: \"oneOfEither\", payload: \"text\", scalar: \"number|boolean\", repeated: false }, { name: \"counts\", payload: \"text\", scalar: \"number\", repeated: true }, { name: \"label\", payload: \"text\", repeated: false }, { name: \"mixed\", payload: \"text\", repeated: false }, { name: \"meta\", payload: \"json\", repeated: false }], additional: { payload: \"text\", scalar: \"boolean\", repeated: false } }"
            ),
            "{module}"
        );
        // A converted part still has its schema's type, without `null`, which a text part never decodes to.
        assert!(
            module.contains("count?: number;\n    ratio?: number;\n    flag?: boolean;"),
            "{module}"
        );
        assert!(
            module.contains(
                "    maybe?: NonNullable<number | null>;\n    either?: number | boolean;\n"
            ),
            "{module}"
        );
    }

    /// An OpenAPI 3.2 response part admitting a scalar and an object whose Encoding Object lists a `text/*` media type beside one that is not text decodes each listed media as its request sends it, the text ones by the scalar of the text side and `application/json` admitted beside the list, by name, by position and streamed.
    #[test]
    fn a_mixed_response_part_listing_text_and_other_media_is_decoded_per_media() {
        let mixed = || json!({ "$ref": "#/components/schemas/Mixed" });
        let listed = |content_type: &str| json!({ "contentType": content_type });
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/named": { "get": {
                    "operationId": "named",
                    "responses": { "200": { "description": "ok", "content": { "multipart/form-data": {
                        "schema": { "type": "object", "properties": {
                            "textImage": mixed(),
                            "textJsonImage": mixed(),
                            "textRangeImage": mixed()
                        } },
                        "encoding": {
                            "textImage": listed("text/plain, image/png"),
                            "textJsonImage": listed("text/plain, application/json, image/png"),
                            "textRangeImage": listed("text/*, image/png")
                        }
                    } } } }
                } },
                "/positional": { "get": {
                    "operationId": "positional",
                    "responses": { "200": { "description": "ok", "content": { "multipart/mixed": {
                        "schema": { "type": "array", "prefixItems": [mixed(), mixed()] },
                        "prefixEncoding": [listed("text/plain, image/png"), listed("text/*, image/png")]
                    } } } }
                } },
                "/stream": { "get": {
                    "operationId": "stream",
                    "responses": { "200": { "description": "ok", "content": { "multipart/mixed": {
                        "itemSchema": mixed(),
                        "itemEncoding": listed("text/plain, application/json, image/png")
                    } } } }
                } }
            },
            "components": { "schemas": {
                "Mixed": { "anyOf": [
                    { "type": "integer" },
                    { "type": "object", "properties": { "a": { "type": "integer" } } }
                ] }
            } }
        });
        let (files, diagnostics) = emit_validation_files(&document, false, false, "off");
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let text_image = "admitted: [\"text/plain\", \"image/png\", \"application/json\"], payloads: [\"text\", \"text\", \"json\"], scalar: \"number\"";
        let text_json_image = "admitted: [\"text/plain\", \"application/json\", \"image/png\"], payloads: [\"text\", \"json\", \"text\"], scalar: \"number\"";
        let text_range_image = "admitted: [\"text/*\", \"image/png\", \"application/json\"], payloads: [\"text\", \"text\", \"json\"], scalar: \"number\"";
        let named = operation_file(&files, "named");
        assert!(
            named.contains(&format!(
                "plan: {{ parts: [{{ name: \"textImage\", payload: \"selected\", {text_image}, repeated: false }}, {{ name: \"textJsonImage\", payload: \"selected\", {text_json_image}, repeated: false }}, {{ name: \"textRangeImage\", payload: \"selected\", {text_range_image}, repeated: false }}], additional: {{ payload: \"wire\", repeated: false }} }}"
            )),
            "{named}"
        );
        let positional = operation_file(&files, "positional");
        assert!(
            positional.contains(&format!(
                "plan: {{ prefix: [{{ naming: {{ kind: \"unnamed\" }}, payload: \"selected\", {text_image} }}, {{ naming: {{ kind: \"unnamed\" }}, payload: \"selected\", {text_range_image} }}], rest: {{ naming: {{ kind: \"unnamed\" }}, payload: \"wire\" }}, required: 2 }}"
            )),
            "{positional}"
        );
        let stream = operation_file(&files, "stream");
        assert!(
            stream.contains(&format!(
                "plan: {{ slot: {{ naming: {{ kind: \"unnamed\" }}, payload: \"selected\", {text_json_image} }}, limit: 67108864 }}"
            )),
            "{stream}"
        );
    }

    #[test]
    fn scalar_part_kinds_follow_openapi_3_0_nullable_and_leave_bytes_alone() {
        let response = scalar_part_response_document(
            "3.0.3",
            json!({ "schema": {
                "type": "object",
                "properties": {
                    "maybe": { "type": "boolean", "nullable": true },
                    "file": { "type": "string", "format": "binary" }
                }
            } }),
        );
        let (files, diagnostics) = emit_files_with_types(response, false, json!({}));
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert!(
            operation_file(&files, "getbundle").contains(
                "parts: [{ name: \"maybe\", payload: \"text\", scalar: \"boolean\", repeated: false }, { name: \"file\", payload: \"binary\", repeated: false }]"
            ),
            "{}",
            operation_file(&files, "getbundle")
        );

        let request = scalar_part_request_document(
            "3.0.3",
            "multipart/form-data",
            json!({ "schema": {
                "type": "object",
                "properties": {
                    "maybe": { "type": "integer", "nullable": true },
                    "counts": { "type": "array", "items": { "type": "number" } },
                    "label": { "type": "string" },
                    "file": { "type": "string", "format": "binary" }
                }
            } }),
        );
        let (files, diagnostics) = emit_files_with_types(request, false, json!({}));
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        // A request part is written from its value whatever its kind, so its descriptor names no scalar.
        assert!(
            operation_file(&files, "upload").contains(
                "{ name: \"maybe\", required: false, repeated: false, wrapper: false, payload: \"text\", contentType: { kind: \"fixed\", value: \"text/plain\" }, filename: false },\n    { name: \"counts\", required: false, repeated: true, wrapper: false, payload: \"text\", contentType: { kind: \"fixed\", value: \"text/plain\" }, filename: false },\n    { name: \"label\", required: false, repeated: false, wrapper: false, payload: \"text\", contentType: { kind: \"fixed\", value: \"text/plain\" }, filename: false },\n    { name: \"file\", required: false, repeated: false, wrapper: false, payload: \"binary\", contentType: { kind: \"fixed\", value: \"application/octet-stream\" }, filename: true },"
            ),
            "{}",
            operation_file(&files, "upload")
        );
    }

    #[test]
    fn scalar_part_kinds_stay_off_the_parts_a_request_sends() {
        let document = scalar_part_request_document(
            "3.1.0",
            "multipart/form-data",
            json!({
                "schema": {
                    "type": "object",
                    "properties": {
                        "picked": { "type": "integer" },
                        "json": { "type": "integer" },
                        "styled": { "type": "boolean" },
                        "gone": { "type": "null" }
                    }
                },
                "encoding": {
                    "picked": { "contentType": "application/json, text/plain" },
                    "json": { "contentType": "application/json" },
                    "styled": { "style": "form", "contentType": "application/json" }
                }
            }),
        );
        let (files, diagnostics) = emit_files_with_types(document, false, json!({}));
        // The styled part's `contentType` is ignored, and said to be.
        assert_eq!(
            diagnostics
                .iter()
                .map(|diagnostic| diagnostic.code)
                .collect::<Vec<_>>(),
            ["OASTS5109"],
            "{diagnostics:#?}"
        );
        // A request part is written from its value whatever its kind, so its descriptor names no scalar.
        assert!(
            operation_file(&files, "upload").contains(
                "{ name: \"picked\", required: false, repeated: false, wrapper: true, payload: \"json\", contentType: { kind: \"selected\", admitted: [\"application/json\", \"text/plain\"] }, payloads: [\"json\", \"text\"], filename: false },\n    { name: \"json\", required: false, repeated: false, wrapper: false, payload: \"json\", contentType: { kind: \"fixed\", value: \"application/json\" }, filename: false },\n    { name: \"styled\", required: false, repeated: false, wrapper: false, payload: \"text\", contentType: { kind: \"none\" }, filename: false },\n    { name: \"gone\", required: false, repeated: false, wrapper: false, payload: \"text\", contentType: { kind: \"fixed\", value: \"text/plain\" }, filename: false },"
            ),
            "{}",
            operation_file(&files, "upload")
        );
        // What a request sends keeps its schema's type.
        assert!(
            operation_file(&files, "upload").contains("    gone?: null;\n"),
            "{}",
            operation_file(&files, "upload")
        );
    }

    #[test]
    fn scalar_part_kinds_reach_openapi_3_2_parts_by_position_and_streamed() {
        let positional = json!({
            "schema": {
                "type": "array",
                "prefixItems": [{ "type": "integer" }, { "type": "string" }],
                "items": { "type": "boolean" }
            },
            "prefixEncoding": [
                { "headers": { "X-Id": { "schema": { "type": "string" } } } },
                {}
            ]
        });
        let mut document =
            scalar_part_request_document("3.2.0", "multipart/mixed", positional.clone());
        document["paths"]["/upload"]["post"]["responses"] = json!({
            "200": { "description": "ok", "content": { "multipart/mixed": positional } }
        });
        document["paths"]["/stream"] = json!({
            "post": {
                "operationId": "stream",
                "requestBody": { "required": true, "content": { "multipart/mixed": { "itemSchema": { "type": "number" } } } },
                "responses": {
                    "200": { "description": "ok", "content": { "multipart/mixed": { "itemSchema": { "type": "boolean" } } } }
                }
            }
        });
        let (files, diagnostics) = emit_files_with_types(document, false, json!({}));
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let upload = operation_file(&files, "upload");
        // A request part is written from its value whatever its kind, so its descriptor names no scalar.
        assert!(
            upload.contains(
                "prefix: [\n      { naming: { kind: \"unnamed\" }, payload: \"text\", contentType: { kind: \"fixed\", value: \"text/plain\" }, wrapper: true, headers: [{ name: \"X-Id\", required: false }] },\n      { naming: { kind: \"unnamed\" }, payload: \"text\", contentType: { kind: \"fixed\", value: \"text/plain\" }, wrapper: false },\n    ],\n    rest: { naming: { kind: \"unnamed\" }, payload: \"text\", contentType: { kind: \"fixed\", value: \"text/plain\" }, wrapper: false },"
            ),
            "{upload}"
        );
        assert!(
            upload.contains(
                "plan: { prefix: [{ naming: { kind: \"unnamed\" }, payload: \"text\", scalar: \"number\", headers: [{ name: \"X-Id\", required: false }] }, { naming: { kind: \"unnamed\" }, payload: \"text\" }], rest: { naming: { kind: \"unnamed\" }, payload: \"text\", scalar: \"boolean\" }, required: 2 }"
            ),
            "{upload}"
        );
        let stream = operation_file(&files, "stream");
        // A streamed request part is written from its value whatever its kind, so its descriptor names no scalar.
        assert!(
            stream.contains(
                "{ naming: { kind: \"unnamed\" }, payload: \"text\", contentType: { kind: \"fixed\", value: \"text/plain\" }, wrapper: false }"
            ),
            "{stream}"
        );
        assert!(
            stream.contains(
                "plan: { slot: { naming: { kind: \"unnamed\" }, payload: \"text\", scalar: \"boolean\" }, limit: 67108864 }"
            ),
            "{stream}"
        );
    }

    #[test]
    fn scalar_part_kinds_follow_the_planned_payload_of_an_openapi_3_2_response_part() {
        let document = scalar_part_response_document(
            "3.2.0",
            json!({
                "schema": {
                    "type": "object",
                    "properties": {
                        "styled": { "type": "integer" },
                        "json": { "type": "integer" },
                        "text": { "type": "number" }
                    }
                },
                "encoding": {
                    "styled": { "style": "form", "contentType": "application/json" },
                    "json": { "contentType": "application/json" },
                    "text": { "contentType": "text/csv" }
                }
            }),
        );
        let (files, diagnostics) = emit_files_with_types(document, false, json!({}));
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert!(
            operation_file(&files, "getbundle").contains(
                "parts: [{ name: \"styled\", payload: \"text\", scalar: \"number\", repeated: false }, { name: \"json\", payload: \"json\", repeated: false }, { name: \"text\", payload: \"text\", scalar: \"number\", repeated: false }]"
            ),
            "{}",
            operation_file(&files, "getbundle")
        );
    }

    /// A multipart response whose number and boolean parts list JSON and text media, by name under `/bundle` and, in OpenAPI 3.2, by position under `/readings`, with `picked` as the version spells a nullable integer; returns the operation modules.
    fn mixed_list_response_modules(version: &str, picked: Value) -> (String, Option<String>) {
        let mut document = scalar_part_response_document(
            version,
            json!({
                "schema": {
                    "type": "object",
                    "properties": {
                        "picked": picked,
                        "flags": { "type": "array", "items": { "type": "boolean" } },
                        "ratio": { "$ref": "#/components/schemas/Count" },
                        "label": { "type": "string" },
                        "only": { "type": "integer" },
                        "odd": { "type": "integer" }
                    }
                },
                "encoding": {
                    "picked": { "contentType": "application/json, text/plain" },
                    "flags": { "contentType": "text/plain, application/json" },
                    "ratio": { "contentType": "application/json, application/xml" },
                    "label": { "contentType": "application/json, text/plain" },
                    "only": { "contentType": "text/plain, text/csv" },
                    "odd": { "contentType": "application/json, text/" }
                }
            }),
        );
        // Only OpenAPI 3.2 orders a multipart body by position.
        let positional = version.starts_with("3.2");
        if positional {
            document["paths"]["/readings"] = json!({
                "get": {
                    "operationId": "readreadings",
                    "responses": { "200": { "description": "ok", "content": { "multipart/mixed": {
                        "schema": { "type": "array", "prefixItems": [{ "type": "integer" }], "items": false },
                        "prefixEncoding": [{ "contentType": "application/json, text/plain" }]
                    } } } }
                }
            });
        }
        let (files, diagnostics) = emit_files_with_types(document, false, json!({}));
        assert_eq!(
            diagnostics
                .iter()
                .map(|diagnostic| (diagnostic.code, diagnostic.json_pointer.as_deref()))
                .collect::<Vec<_>>(),
            if positional {
                Vec::new()
            } else {
                vec![(
                    "OASTS2201",
                    Some("/paths/~1bundle/get/responses/200/content/multipart~1form-data/encoding"),
                )]
            },
            "{version}"
        );
        (
            operation_file(&files, "getbundle"),
            positional.then(|| operation_file(&files, "readreadings")),
        )
    }

    #[test]
    fn a_3_2_scalar_response_part_listed_as_json_and_text_decodes_by_its_media() {
        let (bundle, readings) =
            mixed_list_response_modules("3.2.0", json!({ "type": ["integer", "null"] }));
        let readings = readings.expect("a 3.2 document orders by position");
        // Each media takes the payload the request side sends it under, so a third media that is neither JSON nor text is text, as is a value that does not parse; a string part decodes by its media as well, while a list of text media alone keeps one payload.
        assert!(
            bundle.contains(
                "plan: { parts: [{ name: \"picked\", payload: \"selected\", admitted: [\"application/json\", \"text/plain\"], payloads: [\"json\", \"text\"], scalar: \"number\", repeated: false }, { name: \"flags\", payload: \"selected\", admitted: [\"text/plain\", \"application/json\"], payloads: [\"text\", \"json\"], scalar: \"boolean\", repeated: true }, { name: \"ratio\", payload: \"selected\", admitted: [\"application/json\", \"application/xml\"], payloads: [\"json\", \"text\"], scalar: \"number\", repeated: false }, { name: \"label\", payload: \"selected\", admitted: [\"application/json\", \"text/plain\"], payloads: [\"json\", \"text\"], repeated: false }, { name: \"only\", payload: \"text\", scalar: \"number\", repeated: false }, { name: \"odd\", payload: \"selected\", admitted: [\"application/json\", \"text/\"], payloads: [\"json\", \"text\"], scalar: \"number\", repeated: false }], additional: { payload: \"wire\", repeated: false } }"
            ),
            "{bundle}"
        );
        // The decoded type is the schema's under either media.
        assert!(
            bundle.contains("picked?: number | null;\n    flags?: boolean[];\n    ratio?: Count;\n    label?: string;\n    only?: number;\n    odd?: number;"),
            "{bundle}"
        );
        assert!(
            readings.contains(
                "plan: { prefix: [{ naming: { kind: \"unnamed\" }, payload: \"selected\", admitted: [\"application/json\", \"text/plain\"], payloads: [\"json\", \"text\"], scalar: \"number\" }], rest: null, required: 1 }"
            ),
            "{readings}"
        );
        assert!(
            readings.contains(" A number or boolean part whose media mix JSON and text decodes under the declared media its Content-Type matches, a JSON media as JSON and any other as the number or boolean its text spells, and one matching none of them fails the decode."),
            "{readings}"
        );
        assert!(!readings.contains("mix text and bytes"), "{readings}");
    }

    #[test]
    fn a_scalar_response_part_listed_as_json_and_text_before_3_2_decodes_as_text() {
        // Before OpenAPI 3.2 a response's Encoding Objects are not read, so each part takes its schema's text default, and a nullable one decodes without `null`, since no JSON media is listed.
        let plan = "plan: { parts: [{ name: \"picked\", payload: \"text\", scalar: \"number\", repeated: false }, { name: \"flags\", payload: \"text\", scalar: \"boolean\", repeated: true }, { name: \"ratio\", payload: \"text\", scalar: \"number\", repeated: false }, { name: \"label\", payload: \"text\", repeated: false }, { name: \"only\", payload: \"text\", scalar: \"number\", repeated: false }, { name: \"odd\", payload: \"text\", scalar: \"number\", repeated: false }], additional: { payload: \"wire\", repeated: false } }";
        for (version, picked) in [
            ("3.0.3", json!({ "type": "integer", "nullable": true })),
            ("3.1.0", json!({ "type": ["integer", "null"] })),
        ] {
            let (bundle, _) = mixed_list_response_modules(version, picked);
            assert!(bundle.contains(plan), "{version}: {bundle}");
            assert!(
                bundle.contains("picked?: NonNullable<number | null>;\n    flags?: boolean[];\n    ratio?: Count;\n    label?: string;\n    only?: number;\n    odd?: number;"),
                "{version}: {bundle}"
            );
        }
    }

    #[test]
    fn a_3_2_string_response_part_listed_as_json_and_text_decodes_by_its_media_in_every_shape() {
        // OAS 3.2 §4.15.4.1: the part's own Content-Type says how it parses, so a JSON part `"abc"` is `abc`; each media takes the payload the request side sends it under and the MSW handlers decode it with.
        let listed = json!({ "contentType": "application/json, text/plain" });
        let document = json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/named": { "get": {
                    "operationId": "named",
                    "responses": { "200": { "description": "ok", "content": { "multipart/form-data": {
                        "schema": {
                            "type": "object",
                            "properties": {
                                "word": { "type": "string" },
                                "maybe": { "type": ["string", "null"] },
                                "tags": { "type": "array", "items": { "type": "string" } },
                                "png": { "type": "string" },
                                "upload": { "type": "string", "format": "binary" },
                                "meta": { "type": "object", "properties": { "a": { "type": "integer" } } },
                                "plain": { "type": "string" }
                            }
                        },
                        "encoding": {
                            "word": listed,
                            "maybe": listed,
                            "tags": { "contentType": "text/plain, application/json" },
                            "png": { "contentType": "application/json, image/png" },
                            "upload": { "contentType": "application/json, image/png" },
                            "meta": listed,
                            "plain": { "contentType": "text/plain, text/csv" }
                        }
                    } } } }
                } },
                "/ordered": { "get": {
                    "operationId": "ordered",
                    "responses": { "200": { "description": "ok", "content": { "multipart/mixed": {
                        "schema": { "type": "array", "prefixItems": [{ "type": ["string", "null"] }], "items": false },
                        "prefixEncoding": [listed]
                    } } } }
                } },
                "/streamed": { "get": {
                    "operationId": "streamed",
                    "responses": { "200": { "description": "ok", "content": { "multipart/mixed": {
                        "itemSchema": { "type": "string" },
                        "itemEncoding": listed
                    } } } }
                } }
            }
        });
        let (files, diagnostics) = emit_files_with_types(document, false, json!({}));
        // An object part has no text to decode, so it stays JSON under every media, as before.
        assert_eq!(
            warned(&diagnostics),
            [(
                "OASTS5114",
                "multipart response part 'meta' declares contentType \"text/plain\", but its schema admits no string, so the part decodes as json instead"
            )]
        );
        let named = operation_file(&files, "named");
        // A by-name part, each item of a repeated one and a text arm under a byte media decode by the media they arrive under; an upload keeps its text plan, an object part its JSON one, and a list of text media alone its one payload.
        assert!(
            named.contains(
                "plan: { parts: [{ name: \"word\", payload: \"selected\", admitted: [\"application/json\", \"text/plain\"], payloads: [\"json\", \"text\"], repeated: false }, { name: \"maybe\", payload: \"selected\", admitted: [\"application/json\", \"text/plain\"], payloads: [\"json\", \"text\"], repeated: false }, { name: \"tags\", payload: \"selected\", admitted: [\"text/plain\", \"application/json\"], payloads: [\"text\", \"json\"], repeated: true }, { name: \"png\", payload: \"selected\", admitted: [\"application/json\", \"image/png\"], payloads: [\"json\", \"text\"], repeated: false }, { name: \"upload\", payload: \"text\", repeated: false }, { name: \"meta\", payload: \"json\", repeated: false }, { name: \"plain\", payload: \"text\", repeated: false }], additional: { payload: \"wire\", repeated: false } }"
            ),
            "{named}"
        );
        // The decoded type is the schema's, `null` included, which only the JSON media parses.
        assert_eq!(
            read_data_type(&named),
            "{\n    word?: string;\n    maybe?: string | null;\n    tags?: string[];\n    png?: string;\n    upload?: string;\n    meta?: {\n      a?: number;\n    };\n    plain?: string;\n    [key: string]: unknown;\n  }"
        );
        let ordered = operation_file(&files, "ordered");
        assert!(
            ordered.contains(" A part whose media mix JSON and text decodes under the declared media its Content-Type matches, a JSON media as JSON and any other as its text, and one matching none of them fails the decode."),
            "{ordered}"
        );
        assert!(!ordered.contains("mix text and bytes"), "{ordered}");
        assert!(
            ordered.contains(
                "plan: { prefix: [{ naming: { kind: \"unnamed\" }, payload: \"selected\", admitted: [\"application/json\", \"text/plain\"], payloads: [\"json\", \"text\"] }], rest: null, required: 1 }"
            ),
            "{ordered}"
        );
        assert_eq!(read_data_type(&ordered), "[string | null]");
        let streamed = operation_file(&files, "streamed");
        assert!(
            streamed.contains(
                "plan: { slot: { naming: { kind: \"unnamed\" }, payload: \"selected\", admitted: [\"application/json\", \"text/plain\"], payloads: [\"json\", \"text\"] }, limit: 67108864 }"
            ),
            "{streamed}"
        );
        assert_eq!(read_data_type(&streamed), "AsyncIterable<string>");
    }

    #[test]
    fn scalar_part_kinds_reach_the_parts_of_an_openapi_3_2_nested_part() {
        let content = json!({
            "schema": {
                "type": "object",
                "properties": {
                    "inner": {
                        "type": "object",
                        "properties": { "count": { "type": "integer" }, "flag": { "type": "boolean" } }
                    }
                }
            },
            "encoding": {
                "inner": {
                    "contentType": "multipart/form-data",
                    "encoding": { "count": { "contentType": "text/plain" } }
                }
            }
        });
        let mut document =
            scalar_part_request_document("3.2.0", "multipart/form-data", content.clone());
        document["paths"]["/upload"]["post"]["responses"] = json!({
            "200": { "description": "ok", "content": { "multipart/form-data": content } }
        });
        let (files, diagnostics) = emit_files_with_types(document, false, json!({}));
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let upload = operation_file(&files, "upload");
        // A nested request part is written from its value whatever its kind, so its descriptor names no scalar.
        assert!(
            upload.contains(
                "payload: \"multipart\", contentType: { kind: \"fixed\", value: \"multipart/form-data\" }, filename: false, nested: [{ name: \"count\", required: false, repeated: false, wrapper: false, payload: \"text\", contentType: { kind: \"fixed\", value: \"text/plain\" }, filename: false }, { name: \"flag\", required: false, repeated: false, wrapper: false, payload: \"text\", contentType: { kind: \"fixed\", value: \"text/plain\" }, filename: false }] },"
            ),
            "{upload}"
        );
        assert!(
            upload.contains(
                "{ name: \"inner\", payload: \"multipart\", nested: { parts: [{ name: \"count\", payload: \"text\", scalar: \"number\", repeated: false }, { name: \"flag\", payload: \"text\", scalar: \"boolean\", repeated: false }], additional: { payload: \"wire\", repeated: false } }, repeated: false }"
            ),
            "{upload}"
        );
    }

    /// The `getbundle` module of a `version` document whose `multipart/form-data` response carries the one part `p` of `property`, with `Auto`, a string enum of `auto`, and `schemas` among its components; asserts that `case` compiles without a diagnostic.
    fn closed_string_response_module(
        case: &str,
        version: &str,
        property: Value,
        schemas: Value,
    ) -> String {
        let mut document = scalar_part_response_document(
            version,
            json!({ "schema": { "type": "object", "properties": { "p": property } } }),
        );
        document["components"]["schemas"]["Auto"] = json!({ "type": "string", "enum": ["auto"] });
        for (name, schema) in schemas.as_object().into_iter().flatten() {
            document["components"]["schemas"][name] = schema.clone();
        }
        let (files, diagnostics) = emit_files_with_types(document, false, json!({}));
        assert!(diagnostics.is_empty(), "{case}: {diagnostics:#?}");
        operation_file(&files, "getbundle")
    }

    /// The plan of `closed_string_response_module`'s response, its part `p` described by `content`, its members from `payload` on.
    fn closed_string_named_plan(content: &str) -> String {
        format!(
            "plan: {{ parts: [{{ name: \"p\", {content} }}], additional: {{ payload: \"wire\", repeated: false }} }}"
        )
    }

    /// A named response part admitting a number or a boolean beside only a closed set of strings, `enum`/`const` literals or a closed `format`, carries the kind naming both, and keeps as strings the literals that spell a number beside a number, `true` or `false` beside a boolean, and `null`.
    #[test]
    fn closed_string_parts_carry_a_scalar_beside_the_strings_a_named_3_1_response_part_admits() {
        let number = || json!({ "type": "number" });
        let auto = || json!({ "type": "string", "enum": ["auto"] });
        let text =
            |scalar: &str| format!("payload: \"text\", scalar: \"{scalar}\", repeated: false");
        let mut cases = vec![
            (
                "a number and a literal",
                json!({ "anyOf": [number(), auto()] }),
                text("number|string"),
            ),
            (
                "a boolean and a const",
                json!({ "anyOf": [{ "type": "boolean" }, { "type": "string", "const": "off" }] }),
                text("boolean|string"),
            ),
            (
                "an integer, a boolean and a literal",
                json!({ "anyOf": [{ "type": "integer" }, { "type": "boolean" }, auto()] }),
                text("number|boolean|string"),
            ),
            (
                "a type array with an enum",
                json!({ "type": ["number", "string"], "enum": [1, "auto", "5"] }),
                "payload: \"text\", scalar: \"number|string\", literals: [\"5\"], repeated: false"
                    .to_owned(),
            ),
            (
                "literals spelling a number, null and a boolean the part does not admit",
                json!({ "anyOf": [number(), { "type": "string", "enum": ["5", "null", "true", "abc"] }] }),
                "payload: \"text\", scalar: \"number|string\", literals: [\"5\", \"null\"], repeated: false"
                    .to_owned(),
            ),
            (
                "a typeless enum beside a boolean",
                json!({ "anyOf": [{ "type": "boolean" }, { "enum": ["true", "7"] }] }),
                "payload: \"text\", scalar: \"boolean|string\", literals: [\"true\"], repeated: false"
                    .to_owned(),
            ),
            (
                "a referenced literal",
                json!({ "anyOf": [number(), { "$ref": "#/components/schemas/Auto" }] }),
                text("number|string"),
            ),
            (
                "an open string bounded by an enum",
                json!({ "anyOf": [number(), { "allOf": [{ "type": "string" }, { "enum": ["5", "a"] }] }] }),
                "payload: \"text\", scalar: \"number|string\", literals: [\"5\"], repeated: false"
                    .to_owned(),
            ),
            (
                "two enums keeping the literals both admit",
                json!({ "anyOf": [number(), { "allOf": [{ "enum": ["5", "a"] }, { "enum": ["a", "7"] }] }] }),
                text("number|string"),
            ),
            (
                "two closed branches",
                json!({ "anyOf": [number(), { "enum": ["5"] }, { "type": "string", "format": "date" }] }),
                "payload: \"text\", scalar: \"number|string\", literals: [\"5\"], repeated: false"
                    .to_owned(),
            ),
            (
                "a number set beside the literal",
                json!({ "anyOf": [number(), auto(), { "enum": [1, 2] }] }),
                text("number|string"),
            ),
            (
                "an allOf admitting no string beside the literal",
                json!({ "anyOf": [number(), auto(), { "allOf": [{ "type": "integer" }, { "minimum": 0 }] }] }),
                text("number|string"),
            ),
            (
                "a literal bounding the schema that admits everything",
                json!({ "anyOf": [number(), { "allOf": [true, auto()] }] }),
                text("number|string"),
            ),
            (
                "a const among an enum",
                json!({ "anyOf": [number(), { "type": "string", "enum": ["5", "a"], "const": "5" }] }),
                "payload: \"text\", scalar: \"number|string\", literals: [\"5\"], repeated: false"
                    .to_owned(),
            ),
            (
                "length bounds beside a union",
                json!({ "allOf": [{ "anyOf": [number(), { "type": "string", "enum": ["5", "55", "auto"] }] }, { "minLength": 2 }] }),
                "payload: \"text\", scalar: \"number|string\", literals: [\"55\"], repeated: false"
                    .to_owned(),
            ),
            (
                "length bounds before a union",
                json!({ "allOf": [{ "maxLength": 1 }, { "anyOf": [number(), { "type": "string", "enum": ["5", "55", "auto"] }] }] }),
                "payload: \"text\", scalar: \"number|string\", literals: [\"5\"], repeated: false"
                    .to_owned(),
            ),
            (
                "length bounds as siblings of a union",
                json!({ "anyOf": [number(), { "type": "string", "enum": ["5", "55", "auto"] }], "minLength": 2 }),
                "payload: \"text\", scalar: \"number|string\", literals: [\"55\"], repeated: false"
                    .to_owned(),
            ),
            (
                "a closed format beside an enum",
                json!({ "anyOf": [number(), { "type": "string", "format": "date-time", "enum": ["5", "2024-01-02T03:04:05Z"] }] }),
                text("number|string"),
            ),
            (
                "length bounds dropping literals",
                json!({ "anyOf": [number(), { "type": "string", "enum": ["5", "55", "555", "a"], "minLength": 2, "maxLength": 2 }] }),
                "payload: \"text\", scalar: \"number|string\", literals: [\"55\"], repeated: false"
                    .to_owned(),
            ),
            (
                "a repeated part",
                json!({ "type": "array", "items": { "anyOf": [number(), { "type": "string", "enum": ["5", "auto"] }] } }),
                "payload: \"text\", scalar: \"number|string\", literals: [\"5\"], repeated: true"
                    .to_owned(),
            ),
        ];
        for format in [
            "date-time",
            "date",
            "time",
            "duration",
            "uuid",
            "email",
            "ipv4",
            "ipv6",
            "uri",
        ] {
            cases.push((
                format,
                json!({ "anyOf": [number(), { "type": "string", "format": format }] }),
                text("number|string"),
            ));
        }
        for (case, property, content) in cases {
            let module = closed_string_response_module(case, "3.1.0", property, json!({}));
            let plan = closed_string_named_plan(&content);
            assert!(module.contains(&plan), "{case}: {plan}\n{module}");
        }
    }

    /// A named response part whose strings are left open, by a bare `string`, a `pattern`, a length bound, a format whose grammar admits a scalar's text, an unknown format or a `$ref` cycle, keeps its plain text payload with no scalar.
    #[test]
    fn closed_string_parts_stay_text_where_a_named_response_part_admits_an_open_string() {
        let number = || json!({ "type": "number" });
        let string = |constraint: Value| {
            let mut schema = constraint;
            schema["type"] = json!("string");
            json!({ "anyOf": [number(), schema] })
        };
        let plan = closed_string_named_plan("payload: \"text\", repeated: false");
        for (case, property, schemas) in [
            ("a bare string", string(json!({})), json!({})),
            ("a pattern", string(json!({ "pattern": "^a" })), json!({})),
            (
                "a length bound",
                string(json!({ "maxLength": 3 })),
                json!({}),
            ),
            (
                "hostname",
                string(json!({ "format": "hostname" })),
                json!({}),
            ),
            (
                "uri-reference",
                string(json!({ "format": "uri-reference" })),
                json!({}),
            ),
            (
                "int64 on a string",
                string(json!({ "format": "int64" })),
                json!({}),
            ),
            ("decimal", string(json!({ "format": "decimal" })), json!({})),
            (
                "a literal beside an open string",
                json!({ "anyOf": [number(), { "enum": ["auto"] }, { "type": "string" }] }),
                json!({}),
            ),
            (
                "a reference cycle",
                json!({ "$ref": "#/components/schemas/Loop" }),
                json!({ "Loop": { "anyOf": [
                    { "type": "number" },
                    { "type": "string", "enum": ["a"] },
                    { "$ref": "#/components/schemas/Loop" }
                ] } }),
            ),
            (
                "a composition reaching a reference cycle",
                json!({ "$ref": "#/components/schemas/Knot" }),
                json!({ "Knot": { "allOf": [
                    { "anyOf": [{ "type": "number" }, { "type": "string", "enum": ["a"] }] },
                    { "anyOf": [
                        { "type": "number" },
                        { "type": "string", "enum": ["a"] },
                        { "$ref": "#/components/schemas/Knot" }
                    ] }
                ] } }),
            ),
        ] {
            let module = closed_string_response_module(case, "3.1.0", property, schemas);
            assert!(module.contains(&plan), "{case}: {plan}\n{module}");
        }
    }

    /// A literal reached through a long chain of schemas that each refer twice to the next is read once per schema, so the part plans in linear time rather than once per route through the chain.
    #[test]
    fn closed_string_parts_read_a_shared_reference_once() {
        let depth = 40;
        let mut schemas = serde_json::Map::new();
        for level in 0..depth {
            let next = json!({ "$ref": format!("#/components/schemas/D{}", level + 1) });
            schemas.insert(
                format!("D{level}"),
                json!({ "anyOf": [next.clone(), next] }),
            );
        }
        schemas.insert(
            format!("D{depth}"),
            json!({ "anyOf": [{ "type": "number" }, { "type": "string", "enum": ["5", "auto"] }] }),
        );
        let module = closed_string_response_module(
            "a shared reference chain",
            "3.1.0",
            json!({ "$ref": "#/components/schemas/D0" }),
            Value::Object(schemas),
        );
        let plan = closed_string_named_plan(
            "payload: \"text\", scalar: \"number|string\", literals: [\"5\"], repeated: false",
        );
        assert!(module.contains(&plan), "{plan}\n{module}");
    }

    #[test]
    fn closed_string_parts_drop_null_from_the_decoded_type_of_a_nullable_response_part() {
        let module = closed_string_response_module(
            "a nullable part",
            "3.1.0",
            json!({ "anyOf": [{ "type": "number" }, { "type": "string", "enum": ["auto"] }, { "type": "null" }] }),
            json!({}),
        );
        let plan = closed_string_named_plan(
            "payload: \"text\", scalar: \"number|string\", repeated: false",
        );
        assert!(module.contains(&plan), "{plan}\n{module}");
        // A converted part still has its schema's type, without `null`, which a text part never decodes to.
        assert!(
            module.contains("    p?: NonNullable<number | \"auto\" | null>;\n"),
            "{module}"
        );
    }

    #[test]
    fn closed_string_parts_follow_openapi_3_0_and_its_nullable() {
        let plan = closed_string_named_plan(
            "payload: \"text\", scalar: \"number|string\", repeated: false",
        );
        for (case, property) in [
            (
                "a number and a literal",
                json!({ "anyOf": [{ "type": "number" }, { "type": "string", "enum": ["auto"] }] }),
            ),
            (
                "a nullable number and a literal",
                json!({ "anyOf": [{ "type": "number", "nullable": true }, { "type": "string", "enum": ["auto"] }] }),
            ),
        ] {
            let module = closed_string_response_module(case, "3.0.3", property, json!({}));
            assert!(module.contains(&plan), "{case}: {plan}\n{module}");
        }
    }

    #[test]
    fn closed_string_parts_reach_openapi_3_2_response_parts_by_position_and_streamed() {
        let part = || json!({ "anyOf": [{ "type": "number" }, { "type": "string", "enum": ["5", "auto"] }] });
        let mut document = scalar_part_response_document(
            "3.2.0",
            json!({
                "schema": { "type": "array", "prefixItems": [part()], "items": false }
            }),
        );
        document["paths"]["/bundle"]["get"]["responses"]["200"]["content"] = json!({ "multipart/mixed": { "schema": { "type": "array", "prefixItems": [part()], "items": false } } });
        document["paths"]["/stream"] = json!({ "get": {
            "operationId": "stream",
            "responses": { "200": { "description": "ok", "content": { "multipart/mixed": { "itemSchema": part() } } } }
        } });
        let (files, diagnostics) = emit_files_with_types(document, false, json!({}));
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let positional = operation_file(&files, "getbundle");
        assert!(
            positional.contains(
                "plan: { prefix: [{ naming: { kind: \"unnamed\" }, payload: \"text\", scalar: \"number|string\", literals: [\"5\"] }], rest: null, required: 1 }"
            ),
            "{positional}"
        );
        let stream = operation_file(&files, "stream");
        assert!(
            stream.contains(
                "plan: { slot: { naming: { kind: \"unnamed\" }, payload: \"text\", scalar: \"number|string\", literals: [\"5\"] }, limit: 67108864 }"
            ),
            "{stream}"
        );
    }

    #[test]
    fn a_3_2_closed_string_parts_listed_as_json_and_text_decode_by_their_media() {
        let part =
            || json!({ "anyOf": [{ "type": "number" }, { "type": "string", "enum": ["auto"] }] });
        let listed = || json!({ "contentType": "application/json, text/plain" });
        let mut document = scalar_part_response_document(
            "3.2.0",
            json!({
                "schema": { "type": "object", "properties": { "p": part() } },
                "encoding": { "p": listed() }
            }),
        );
        document["paths"]["/readings"] = json!({ "get": {
            "operationId": "readreadings",
            "responses": { "200": { "description": "ok", "content": { "multipart/mixed": {
                "schema": { "type": "array", "prefixItems": [part()], "items": false },
                "prefixEncoding": [listed()]
            } } } }
        } });
        let (files, diagnostics) = emit_files_with_types(document, false, json!({}));
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let selected = "payload: \"selected\", admitted: [\"application/json\", \"text/plain\"], payloads: [\"json\", \"text\"], scalar: \"number|string\"";
        let bundle = operation_file(&files, "getbundle");
        let plan = closed_string_named_plan(&format!("{selected}, repeated: false"));
        assert!(bundle.contains(&plan), "{plan}\n{bundle}");
        let readings = operation_file(&files, "readreadings");
        assert!(
            readings.contains(&format!(
                "plan: {{ prefix: [{{ naming: {{ kind: \"unnamed\" }}, {selected} }}], rest: null, required: 1 }}"
            )),
            "{readings}"
        );
        assert!(
            readings.contains(" A part admitting a number or boolean and a closed set of strings whose media mix JSON and text decodes under the declared media its Content-Type matches, a JSON media as JSON and any other as the number or boolean its text spells or else as its text, except the text null, which fails the decode unless it is one of the part's strings, and one matching none of them fails the decode."),
            "{readings}"
        );
        // The part's text may be one of its strings, so the note for a part admitting only a number or a boolean does not describe it.
        assert!(
            !readings.contains(" A number or boolean part whose media mix JSON and text"),
            "{readings}"
        );
    }

    #[test]
    fn closed_string_parts_reach_the_text_side_of_a_part_admitting_an_object() {
        let object = || json!({ "type": "object", "properties": { "a": { "type": "integer" } } });
        let by_value = "payload: \"selected\", admitted: [\"text/plain\", \"application/json\"], payloads: [\"text\", \"json\"]";
        for (case, strings, scalar) in [
            (
                "a literal",
                json!(["auto"]),
                "scalar: \"number|string\"".to_owned(),
            ),
            (
                "a literal spelling a number",
                json!(["5", "auto"]),
                "scalar: \"number|string\", literals: [\"5\"]".to_owned(),
            ),
        ] {
            let module = closed_string_response_module(
                case,
                "3.1.0",
                json!({ "anyOf": [{ "type": "number" }, { "type": "string", "enum": strings }, object()] }),
                json!({}),
            );
            let plan = closed_string_named_plan(&format!("{by_value}, {scalar}, repeated: false"));
            assert!(module.contains(&plan), "{case}: {plan}\n{module}");
        }
    }

    #[test]
    fn closed_string_parts_stay_off_the_parts_a_request_sends() {
        let document = scalar_part_request_document(
            "3.1.0",
            "multipart/form-data",
            json!({ "schema": { "type": "object", "properties": {
                "p": { "anyOf": [{ "type": "number" }, { "type": "string", "enum": ["auto"] }] },
                "q": { "anyOf": [{ "type": "number" }, { "type": "string", "enum": ["5", "auto"] }] }
            } } }),
        );
        let (files, diagnostics) = emit_files_with_types(document, false, json!({}));
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let upload = operation_file(&files, "upload");
        // A request part is written from its value whatever its kind, so its descriptor names neither a scalar nor literals.
        assert!(
            upload.contains(
                "  body: multipartBody([\n    { name: \"p\", required: false, repeated: false, wrapper: false, payload: \"text\", contentType: { kind: \"fixed\", value: \"text/plain\" }, filename: false },\n    { name: \"q\", required: false, repeated: false, wrapper: false, payload: \"text\", contentType: { kind: \"fixed\", value: \"text/plain\" }, filename: false },\n  ]),"
            ),
            "{upload}"
        );
    }

    /// An OpenAPI 3.2 document whose responses carry text parts admitting `null`, by name, by position, streamed and nested.
    fn nullable_text_part_response_document() -> Value {
        let response =
            |content: Value| json!({ "200": { "description": "ok", "content": content } });
        json!({
            "openapi": "3.2.0",
            "info": { "title": "t", "version": "1" },
            "paths": {
                "/named": { "get": { "operationId": "named", "responses": response(json!({ "multipart/form-data": {
                    "schema": {
                        "type": "object",
                        "properties": {
                            "label": { "type": ["string", "null"] },
                            "level": { "type": ["integer", "null"] },
                            "gone": { "type": "null" },
                            "nothing": false,
                            "tags": { "type": "array", "items": { "type": ["string", "null"] } },
                            "meta": { "type": ["object", "null"], "properties": { "a": { "type": "integer" } } },
                            "picked": { "type": ["string", "null"] },
                            "either": { "type": "null" }
                        },
                        "additionalProperties": { "type": "null" }
                    },
                    "encoding": {
                        "picked": { "contentType": "application/json, text/plain" },
                        "either": { "contentType": "application/json, text/plain" }
                    }
                } })) } },
                "/ordered": { "get": { "operationId": "ordered", "responses": response(json!({ "multipart/mixed": {
                    "schema": {
                        "type": "array",
                        "prefixItems": [{ "type": "null" }, { "type": ["string", "null"] }],
                        "items": { "type": ["integer", "null"] }
                    }
                } })) } },
                "/streamed": { "get": { "operationId": "streamed", "responses": response(json!({ "multipart/mixed": {
                    "itemSchema": { "type": ["string", "null"] }
                } })) } },
                "/nested": { "get": { "operationId": "nested", "responses": response(json!({ "multipart/form-data": {
                    "schema": {
                        "type": "object",
                        "properties": {
                            "inner": {
                                "type": "object",
                                "properties": { "note": { "type": ["string", "null"] } }
                            }
                        }
                    },
                    "encoding": {
                        "inner": {
                            "contentType": "multipart/form-data",
                            "encoding": { "note": { "contentType": "text/plain" } }
                        }
                    }
                } })) } }
            }
        })
    }

    /// The warnings among `diagnostics` as (code, message).
    fn warned(diagnostics: &[Diagnostic]) -> Vec<(&str, &str)> {
        diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.severity == Severity::Warning)
            .map(|diagnostic| (diagnostic.code, diagnostic.message.as_str()))
            .collect()
    }

    /// The warning on `nullable_text_part_response_document`'s `ordered` response, whose first part is decoded as text and admits only null.
    const ORDERED_NULL_SLOT_WARNING: (&str, &str) = (
        "OASTS5209",
        "response '200' media 'multipart/mixed' is decoded by position but no body the client can decode satisfies its schema: part 0 admits only null, which a text part never decodes to, and every body needs part 0 (one per prefixItems entry, each required here), and the client validates no multipart response, so every response under this media fails with outcome \"response-decode\" or resolves with parts its schema refuses",
    );

    #[test]
    fn a_text_response_part_never_decodes_to_null_in_any_shape() {
        let (files, diagnostics) =
            emit_files_with_types(nullable_text_part_response_document(), false, json!({}));
        assert_eq!(warned(&diagnostics), [ORDERED_NULL_SLOT_WARNING]);
        let named = operation_file(&files, "named");
        // A nullable text part, each item of a repeated one and an `additionalProperties` one decode without `null`; a part admitting only null or nothing converts no text; a JSON part, and a part listing a JSON media, which decodes by the media it arrives under, keep `null`, which JSON parses.
        assert_eq!(
            read_data_type(&named),
            "{\n    label?: NonNullable<string | null>;\n    level?: NonNullable<number | null>;\n    gone?: NonNullable<null>;\n    nothing?: never;\n    tags?: NonNullable<string | null>[];\n    meta?: {\n      a?: number;\n    } | null;\n    picked?: string | null;\n    either?: null;\n    [key: string]: NonNullable<null> | NonNullable<string | null> | NonNullable<number | null> | never | NonNullable<string | null>[] | {\n      a?: number;\n    } | null | string | null | null;\n  }"
        );
        assert!(
            named.contains(
                "plan: { parts: [{ name: \"label\", payload: \"text\", repeated: false }, { name: \"level\", payload: \"text\", scalar: \"number\", repeated: false }, { name: \"gone\", payload: \"text\", scalar: \"never\", repeated: false }, { name: \"nothing\", payload: \"text\", scalar: \"never\", repeated: false }, { name: \"tags\", payload: \"text\", repeated: true }, { name: \"meta\", payload: \"json\", repeated: false }, { name: \"picked\", payload: \"selected\", admitted: [\"application/json\", \"text/plain\"], payloads: [\"json\", \"text\"], repeated: false }, { name: \"either\", payload: \"selected\", admitted: [\"application/json\", \"text/plain\"], payloads: [\"json\", \"text\"], scalar: \"never\", repeated: false }], additional: { payload: \"text\", scalar: \"never\", repeated: false } }"
            ),
            "{named}"
        );
        let ordered = operation_file(&files, "ordered");
        assert_eq!(
            read_data_type(&ordered),
            "[NonNullable<null>, NonNullable<string | null>, ...(NonNullable<number | null>)[]]"
        );
        assert!(
            ordered.contains(
                "plan: { prefix: [{ naming: { kind: \"unnamed\" }, payload: \"text\", scalar: \"never\" }, { naming: { kind: \"unnamed\" }, payload: \"text\" }], rest: { naming: { kind: \"unnamed\" }, payload: \"text\", scalar: \"number\" }, required: 2 }"
            ),
            "{ordered}"
        );
        assert_eq!(
            read_data_type(&operation_file(&files, "streamed")),
            "AsyncIterable<NonNullable<string | null>>"
        );
        assert_eq!(
            read_data_type(&operation_file(&files, "nested")),
            "{\n    inner?: {\n      note?: NonNullable<string | null>;\n      [key: string]: unknown;\n    };\n    [key: string]: unknown;\n  }"
        );
    }

    #[test]
    fn a_null_only_response_part_listing_json_and_text_decodes_null_under_its_json_media_alone() {
        let mut document = nullable_text_part_response_document();
        document["paths"]["/picked"] = json!({ "get": { "operationId": "picked", "responses": { "200": {
            "description": "ok",
            "content": { "multipart/mixed": {
                "schema": { "type": "array", "prefixItems": [{ "type": "null" }], "items": false },
                "prefixEncoding": [{ "contentType": "application/json, text/plain" }]
            } }
        } } } });
        let (files, diagnostics) = emit_files_with_types(document, false, json!({}));
        // The `picked` part decodes `null` under its JSON media, so only `ordered` warns.
        assert_eq!(warned(&diagnostics), [ORDERED_NULL_SLOT_WARNING]);
        let picked = operation_file(&files, "picked");
        assert_eq!(read_data_type(&picked), "[null]");
        assert!(
            picked.contains(
                "plan: { prefix: [{ naming: { kind: \"unnamed\" }, payload: \"selected\", admitted: [\"application/json\", \"text/plain\"], payloads: [\"json\", \"text\"], scalar: \"never\" }], rest: null, required: 1 }"
            ),
            "{picked}"
        );
        assert!(
            picked.contains(" A part admitting only null or nothing whose media mix JSON and text decodes under a JSON media as JSON, and fails the decode under any other media or a Content-Type matching none of them, since a text part never decodes to null.\n"),
            "{picked}"
        );
        assert!(!picked.contains("A number or boolean part"), "{picked}");
    }

    #[test]
    fn a_repeated_text_response_part_whose_array_is_a_component_drops_null_through_the_component() {
        // The item type is read through the component the module imports, never inlined from inside it.
        let mut document = scalar_part_response_document(
            "3.1.0",
            json!({ "schema": {
                "type": "object",
                "properties": {
                    "refs": { "$ref": "#/components/schemas/Refs" },
                    "tags": { "$ref": "#/components/schemas/Tags" },
                    "notes": { "$ref": "#/components/schemas/Notes" },
                    "counts": { "$ref": "#/components/schemas/Counts" }
                }
            } }),
        );
        // `Notes` and `Counts` admit `null` beside their arrays, and `null` has no index signature.
        document["components"]["schemas"] = json!({
            "Item": { "type": ["string", "null"] },
            "Refs": { "type": "array", "items": { "$ref": "#/components/schemas/Item" } },
            "Tags": { "type": "array", "items": { "type": ["string", "null"] } },
            "Notes": { "type": ["array", "null"], "items": { "type": ["string", "null"] } },
            "Counts": { "type": ["array", "null"], "items": { "type": ["integer", "null"] } }
        });
        let (files, diagnostics) = emit_files_with_types(document, false, json!({}));
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let module = operation_file(&files, "getbundle");
        assert_eq!(
            read_data_type(&module),
            "{\n    refs?: NonNullable<NonNullable<Refs>[number]>[];\n    tags?: NonNullable<NonNullable<Tags>[number]>[];\n    notes?: NonNullable<NonNullable<Notes>[number]>[];\n    counts?: NonNullable<NonNullable<Counts>[number]>[];\n    [key: string]: unknown;\n  }"
        );
        assert!(
            module.contains("import type { Counts } from \"../../types/components/counts.js\";\nimport type { Notes } from \"../../types/components/notes.js\";\nimport type { Refs } from \"../../types/components/refs.js\";\nimport type { Tags } from \"../../types/components/tags.js\";\n"),
            "{module}"
        );
        assert!(!module.contains("Item"), "{module}");
    }
}
