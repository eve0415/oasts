//! OpenAPI 3.2 Security Scheme fields and URI-keyed security requirements, compiled from documents on disk.

use std::path::Path;

use serde_json::{Value, json};
use tempfile::TempDir;

use crate::config::load_single;
use crate::diag::{Diagnostic, DiagnosticSink, Severity};
use crate::emit::GeneratedFile;
use crate::inputs::InputRecorder;
use crate::ir::{Ir, OAuthFlow, SecKind, SecurityRequirement};
use crate::loader::{DocumentGraph, load_graph};
use crate::pipeline::compile;
use crate::source::FetcherHandle;

/// Writes `documents` (the first is the entry) and a types-and-client config into a fresh directory.
fn workspace(documents: &[(&str, Value)]) -> TempDir {
    workspace_with_limits(documents, json!({}))
}

/// [`workspace`] with the given config `limits`.
fn workspace_with_limits(documents: &[(&str, Value)], limits: Value) -> TempDir {
    let temp = TempDir::new().expect("temp directory");
    let config = json!({
        "schemaVersion": 1,
        "input": { "path": documents[0].0 },
        "output": "generated",
        "artifacts": { "types": true, "client": true },
        "client": { "authEnforcement": "types" },
        "validation": { "engine": "off", "unchecked": "allow" },
        "limits": limits
    });
    std::fs::write(
        temp.path().join("oasts.json"),
        serde_json::to_vec(&config).expect("config json"),
    )
    .expect("write config");
    for (name, document) in documents {
        std::fs::write(
            temp.path().join(name),
            serde_json::to_vec(document).expect("document json"),
        )
        .expect("write document");
    }
    temp
}

fn graph(temp: &TempDir) -> (Option<DocumentGraph>, DiagnosticSink) {
    let config = load_single(Some(Path::new("oasts.json")), temp.path()).expect("config");
    let mut sink = DiagnosticSink::new();
    let graph = load_graph(&config, &mut InputRecorder::off(), &mut sink);
    (graph, sink)
}

fn parse_documents(documents: &[(&str, Value)]) -> (TempDir, DocumentGraph, Ir, DiagnosticSink) {
    let temp = workspace(documents);
    let (graph, mut sink) = graph(&temp);
    let graph = graph.unwrap_or_else(|| panic!("graph: {:?}", sink.as_slice()));
    let ir = super::parse(&graph, &mut sink).expect("supported version");
    (temp, graph, ir, sink)
}

fn compile_documents(
    documents: &[(&str, Value)],
) -> (TempDir, Option<Vec<GeneratedFile>>, DiagnosticSink) {
    let temp = workspace(documents);
    let config = load_single(Some(Path::new("oasts.json")), temp.path()).expect("config");
    let mut sink = DiagnosticSink::new();
    let files = compile(
        &config,
        FetcherHandle::None,
        true,
        &mut InputRecorder::off(),
        &mut sink,
    );
    (temp, files, sink)
}

fn document(version: &str, schemes: Value, paths: Value) -> Value {
    json!({
        "openapi": version,
        "info": { "title": "t", "version": "1" },
        "servers": [{ "url": "https://api.example.test" }],
        "components": { "securitySchemes": schemes },
        "paths": paths
    })
}

/// One `GET` operation per entry, each with the given security requirements.
fn operations(requirements: &[(&str, Value)]) -> Value {
    let mut paths = serde_json::Map::new();
    for (index, (operation_id, security)) in requirements.iter().enumerate() {
        paths.insert(
            format!("/op{index}"),
            json!({
                "get": {
                    "operationId": operation_id,
                    "security": security,
                    "responses": { "204": { "description": "ok" } }
                }
            }),
        );
    }
    Value::Object(paths)
}

fn header_key(name: &str) -> Value {
    json!({ "type": "apiKey", "in": "header", "name": name })
}

fn scheme_names(ir: &Ir) -> Vec<&str> {
    ir.security_schemes
        .iter()
        .map(|scheme| scheme.name.as_str())
        .collect()
}

fn operation_security(ir: &Ir, operation_id: &str) -> Vec<SecurityRequirement> {
    ir.operations
        .iter()
        .find(|operation| operation.operation_id.as_deref() == Some(operation_id))
        .and_then(|operation| operation.security.clone())
        .expect("operation security")
}

fn requirement(entries: &[(&str, &[&str])]) -> SecurityRequirement {
    entries
        .iter()
        .map(|(name, scopes)| {
            (
                (*name).to_owned(),
                scopes.iter().map(|scope| (*scope).to_owned()).collect(),
            )
        })
        .collect()
}

fn codes(sink: &DiagnosticSink) -> Vec<(&'static str, Severity)> {
    sink.as_slice()
        .iter()
        .map(|diagnostic| (diagnostic.code, diagnostic.severity))
        .collect()
}

fn only<'sink>(sink: &'sink DiagnosticSink, code: &str) -> Vec<&'sink Diagnostic> {
    sink.as_slice()
        .iter()
        .filter(|diagnostic| diagnostic.code == code)
        .collect()
}

fn auth_module(files: &[GeneratedFile]) -> &str {
    files
        .iter()
        .find(|file| file.relative_path.ends_with("client/auth.ts"))
        .map(|file| file.content.as_str())
        .expect("auth module")
}

#[test]
fn uri_keys_reach_schemes_in_this_and_another_document() {
    let entry = document(
        "3.2.0",
        json!({ "local": header_key("X-Local") }),
        operations(&[
            (
                "fragment",
                json!([{ "#/components/securitySchemes/local": ["r"] }]),
            ),
            (
                "relative",
                json!([{ "./schemes.json#/components/securitySchemes/partner": [] }]),
            ),
            (
                "both",
                json!([{
                    "#/components/securitySchemes/local": [],
                    "schemes.json#/components/securitySchemes/partner": []
                }]),
            ),
        ]),
    );
    let schemes =
        json!({ "components": { "securitySchemes": { "partner": header_key("X-Partner") } } });
    let (_temp, graph, ir, sink) =
        parse_documents(&[("openapi.json", entry), ("schemes.json", schemes)]);
    assert!(sink.as_slice().is_empty(), "{:?}", sink.as_slice());
    assert_eq!(graph.documents().len(), 2);
    assert_eq!(scheme_names(&ir), ["local", "partner"]);
    assert!(
        ir.security_schemes[1]
            .source
            .source_id
            .ends_with("schemes.json")
    );
    assert_eq!(
        ir.security_schemes[1].source.json_pointer,
        "/components/securitySchemes/partner"
    );
    assert_eq!(
        operation_security(&ir, "fragment"),
        [requirement(&[("local", &["r"])])]
    );
    assert_eq!(
        operation_security(&ir, "relative"),
        [requirement(&[("partner", &[])])]
    );
    assert_eq!(
        operation_security(&ir, "both"),
        [requirement(&[("local", &[]), ("partner", &[])])]
    );
}

#[test]
fn reached_scheme_names_avoid_component_names_and_unresolved_keys() {
    let entry = document(
        "3.2.0",
        json!({ "partner": header_key("X-Own") }),
        operations(&[
            (
                "reached",
                json!([{ "./schemes.json#/components/securitySchemes/partner": [] }]),
            ),
            (
                "ghostly",
                json!([{ "./schemes.json#/components/securitySchemes/ghost": [] }]),
            ),
            ("typo", json!([{ "ghost": [] }])),
        ]),
    );
    let schemes = json!({ "components": { "securitySchemes": {
        "partner": header_key("X-Partner"),
        "ghost": header_key("X-Ghost")
    } } });
    let (_temp, _graph, ir, _sink) =
        parse_documents(&[("openapi.json", entry), ("schemes.json", schemes)]);
    assert_eq!(scheme_names(&ir), ["partner", "partner_1", "ghost_1"]);
    assert_eq!(
        operation_security(&ir, "reached"),
        [requirement(&[("partner_1", &[])])]
    );
    assert_eq!(
        operation_security(&ir, "ghostly"),
        [requirement(&[("ghost_1", &[])])]
    );
    assert_eq!(
        operation_security(&ir, "typo"),
        [requirement(&[("ghost", &[])])]
    );
}

#[test]
fn keys_reaching_one_scheme_name_it_once() {
    let entry = document(
        "3.2.0",
        json!({
            "local": header_key("X-Local"),
            "aliased": { "$ref": "./schemes.json#/components/securitySchemes/shared" }
        }),
        operations(&[
            (
                "merged",
                json!([{ "local": ["a"], "#/components/securitySchemes/local": ["b", "a"] }]),
            ),
            (
                "viaAlias",
                json!([{ "./schemes.json#/components/securitySchemes/shared": [] }]),
            ),
            (
                "direct",
                json!([{ "./schemes.json#/components/securitySchemes/partner": [] }]),
            ),
            (
                "again",
                json!([{ "schemes.json#/components/securitySchemes/partner": [] }]),
            ),
        ]),
    );
    let schemes = json!({ "components": { "securitySchemes": {
        "shared": header_key("X-Shared"),
        "partner": header_key("X-Partner")
    } } });
    let (_temp, _graph, ir, sink) =
        parse_documents(&[("openapi.json", entry), ("schemes.json", schemes)]);
    assert!(sink.as_slice().is_empty(), "{:?}", sink.as_slice());
    assert_eq!(scheme_names(&ir), ["local", "aliased", "partner"]);
    assert_eq!(
        operation_security(&ir, "merged"),
        [requirement(&[("local", &["a", "b"])])]
    );
    assert_eq!(
        operation_security(&ir, "viaAlias"),
        [requirement(&[("aliased", &[])])]
    );
    assert_eq!(
        operation_security(&ir, "direct"),
        [requirement(&[("partner", &[])])]
    );
    assert_eq!(
        operation_security(&ir, "again"),
        [requirement(&[("partner", &[])])]
    );
}

#[test]
fn a_reference_inside_a_reached_scheme_is_loaded_and_named_by_the_key_target() {
    let entry = document(
        "3.2.0",
        json!({}),
        operations(&[(
            "chained",
            json!([{ "./schemes.json#/components/securitySchemes/partner": [] }]),
        )]),
    );
    let schemes = json!({ "openapi": "3.2.0", "components": { "securitySchemes": {
        "partner": { "$ref": "./more.json#/key" }
    } } });
    let more = json!({ "key": header_key("X-More") });
    let (_temp, graph, ir, sink) = parse_documents(&[
        ("openapi.json", entry),
        ("schemes.json", schemes),
        ("more.json", more),
    ]);
    assert!(sink.as_slice().is_empty(), "{:?}", sink.as_slice());
    assert_eq!(graph.documents().len(), 3);
    assert_eq!(scheme_names(&ir), ["partner"]);
    assert_eq!(ir.security_schemes[0].source.json_pointer, "/key");
    assert_eq!(
        ir.security_schemes[0].kind,
        SecKind::ApiKey {
            location: crate::ir::ParamLocation::Header,
            name: "X-More".to_owned()
        }
    );
}

#[test]
fn root_and_parallel_parsed_operations_resolve_uri_keys() {
    let key = "./schemes.json#/components/securitySchemes/partner";
    let requirements = (0..70)
        .map(|index| (format!("op{index}"), json!([{ key: [] }])))
        .collect::<Vec<_>>();
    let borrowed = requirements
        .iter()
        .map(|(id, security)| (id.as_str(), security.clone()))
        .collect::<Vec<_>>();
    let mut entry = document(
        "3.2.0",
        json!({ "own": header_key("X-Own") }),
        operations(&borrowed),
    );
    entry["security"] = json!([{ key: [] }]);
    let schemes =
        json!({ "components": { "securitySchemes": { "partner": header_key("X-Partner") } } });
    let (_temp, _graph, ir, _sink) =
        parse_documents(&[("openapi.json", entry), ("schemes.json", schemes)]);
    assert_eq!(scheme_names(&ir), ["own", "partner"]);
    assert_eq!(ir.root_security, [requirement(&[("partner", &[])])]);
    assert_eq!(ir.operations.len(), 70);
    for operation in &ir.operations {
        assert_eq!(
            operation.security.as_deref(),
            Some(&[requirement(&[("partner", &[])])][..])
        );
    }
}

#[test]
fn an_undeclared_key_in_3_2_stays_an_undeclared_scheme() {
    let entry = document(
        "3.2.0",
        json!({ "bearerAuth": { "type": "http", "scheme": "bearer" } }),
        operations(&[
            ("typo", json!([{ "bearerAuht": [] }])),
            (
                "missingPointer",
                json!([{ "./schemes.json#/components/securitySchemes/nope": [] }]),
            ),
            ("notAScheme", json!([{ "#/info": [] }])),
            ("notAnObject", json!([{ "#/openapi": [] }])),
            ("missingFile", json!([{ "./missing.json#/x": [] }])),
        ]),
    );
    let schemes = json!({ "components": { "securitySchemes": {} } });
    let (_temp, files, sink) =
        compile_documents(&[("openapi.json", entry), ("schemes.json", schemes)]);
    assert!(files.is_none());
    let undeclared = only(&sink, "OASTS5402");
    assert_eq!(undeclared.len(), 5, "{:?}", sink.as_slice());
    assert!(undeclared[0].message.contains(
        "'bearerAuht', which is neither declared in components.securitySchemes nor a URI reference that resolves to a Security Scheme Object"
    ));
    assert!(
        undeclared[1]
            .message
            .contains("'./schemes.json#/components/securitySchemes/nope'")
    );
    assert!(undeclared[2].message.contains("'#/info'"));
    assert!(undeclared[3].message.contains("'#/openapi'"));
    assert!(undeclared[4].message.contains("'./missing.json#/x'"));
    assert_eq!(sink.as_slice().len(), 5, "{:?}", sink.as_slice());
}

#[test]
fn an_undeclared_key_loads_nothing() {
    let entry = document(
        "3.2.0",
        json!({}),
        operations(&[("typo", json!([{ "bearerAuht": [] }]))]),
    );
    let temp = workspace(&[("openapi.json", entry)]);
    let (graph, sink) = graph(&temp);
    assert!(sink.as_slice().is_empty(), "{:?}", sink.as_slice());
    assert_eq!(graph.expect("graph").documents().len(), 1);
}

#[test]
fn uri_keys_before_3_2_are_undeclared_schemes_and_load_nothing() {
    let entry = document(
        "3.1.0",
        json!({}),
        operations(&[(
            "relative",
            json!([{ "./schemes.json#/components/securitySchemes/partner": [] }]),
        )]),
    );
    let schemes =
        json!({ "components": { "securitySchemes": { "partner": header_key("X-Partner") } } });
    let documents = [("openapi.json", entry), ("schemes.json", schemes)];
    let temp = workspace(&documents);
    let (graph, _sink) = graph(&temp);
    assert_eq!(graph.expect("graph").documents().len(), 1);
    let (_temp, files, sink) = compile_documents(&documents);
    assert!(files.is_none());
    let undeclared = only(&sink, "OASTS5402");
    assert_eq!(undeclared.len(), 1);
    assert!(
        undeclared[0]
            .message
            .ends_with("which is not declared in components.securitySchemes")
    );
}

#[test]
fn a_path_item_kept_under_an_extension_resolves_uri_keys() {
    let mut entry = document(
        "3.2.0",
        json!({}),
        json!({ "/a": { "$ref": "#/x-pathItems/A" } }),
    );
    entry["x-pathItems"] = json!({ "A": { "get": {
        "operationId": "kept",
        "security": [{ "./schemes.json#/components/securitySchemes/partner": [] }],
        "responses": { "204": { "description": "ok" } }
    } } });
    let schemes =
        json!({ "components": { "securitySchemes": { "partner": header_key("X-Partner") } } });
    let (_temp, graph, ir, sink) =
        parse_documents(&[("openapi.json", entry), ("schemes.json", schemes)]);
    assert!(sink.as_slice().is_empty(), "{:?}", sink.as_slice());
    assert_eq!(graph.documents().len(), 2);
    assert_eq!(
        operation_security(&ir, "kept"),
        [requirement(&[("partner", &[])])]
    );
}

#[test]
fn a_bare_key_is_never_retrieved_as_a_document() {
    // `whole` loads `schemes.json` through a `$ref`, so only the bare-name rule keeps the key `schemes.json` from resolving to it.
    let entry = document(
        "3.2.0",
        json!({ "whole": { "$ref": "./schemes.json" } }),
        operations(&[
            ("file", json!([{ "schemes.json": [] }])),
            ("directory", json!([{ "nested": [] }])),
        ]),
    );
    let documents = [
        ("openapi.json", entry),
        ("schemes.json", header_key("X-Whole")),
    ];
    let temp = workspace(&documents);
    std::fs::create_dir(temp.path().join("nested")).expect("directory");
    let (graph, sink) = graph(&temp);
    assert!(sink.as_slice().is_empty(), "{:?}", sink.as_slice());
    assert_eq!(graph.expect("graph").documents().len(), 2);
    let (_temp, files, sink) = compile_documents(&documents);
    assert!(files.is_none());
    assert_eq!(
        codes(&sink),
        [
            ("OASTS5402", Severity::Error),
            ("OASTS5402", Severity::Error)
        ]
    );
}

#[test]
fn a_key_naming_a_component_by_pointer_is_that_component() {
    let entry = document(
        "3.2.0",
        json!({
            "alias": { "$ref": "#/components/securitySchemes/target" },
            "target": header_key("X-Target")
        }),
        operations(&[
            (
                "byPointer",
                json!([{ "#/components/securitySchemes/target": [] }]),
            ),
            (
                "byAlias",
                json!([{ "#/components/securitySchemes/alias": [] }]),
            ),
        ]),
    );
    let (_temp, _graph, ir, sink) = parse_documents(&[("openapi.json", entry)]);
    assert!(sink.as_slice().is_empty(), "{:?}", sink.as_slice());
    assert_eq!(scheme_names(&ir), ["alias", "target"]);
    assert_eq!(
        operation_security(&ir, "byPointer"),
        [requirement(&[("target", &[])])]
    );
    assert_eq!(
        operation_security(&ir, "byAlias"),
        [requirement(&[("alias", &[])])]
    );
}

#[test]
fn a_remote_uri_key_is_refused_like_a_remote_reference() {
    let entry = document(
        "3.2.0",
        json!({}),
        operations(&[(
            "remote",
            json!([{ "https://schemes.example.test/s.json#/components/securitySchemes/x": [] }]),
        )]),
    );
    let temp = workspace(&[("openapi.json", entry)]);
    let (graph, sink) = graph(&temp);
    assert!(graph.is_none());
    assert_eq!(codes(&sink), [("OASTS2021", Severity::Error)]);
    assert_eq!(
        sink.as_slice()[0].json_pointer.as_deref(),
        Some(
            "/paths/~1op0/get/security/0/https:~1~1schemes.example.test~1s.json#~1components~1securitySchemes~1x"
        )
    );
}

#[test]
fn a_component_name_that_looks_like_a_uri_wins_and_is_warned_about() {
    let key = "./schemes.json#/components/securitySchemes/partner";
    let entry = document(
        "3.2.0",
        json!({ key: header_key("X-Hijack"), "plain.name-ok_1": header_key("X-Plain") }),
        operations(&[("hijacked", json!([{ key: [] }]))]),
    );
    let schemes =
        json!({ "components": { "securitySchemes": { "partner": header_key("X-Partner") } } });
    let (_temp, graph, ir, sink) =
        parse_documents(&[("openapi.json", entry), ("schemes.json", schemes)]);
    assert_eq!(graph.documents().len(), 1);
    assert_eq!(scheme_names(&ir), [key, "plain.name-ok_1"]);
    assert_eq!(
        operation_security(&ir, "hijacked"),
        [requirement(&[(key, &[])])]
    );
    assert_eq!(codes(&sink), [("OASTS2119", Severity::Warning)]);
    assert_eq!(
        sink.as_slice()[0].json_pointer.as_deref(),
        Some("/components/securitySchemes/.~1schemes.json#~1components~1securitySchemes~1partner")
    );
}

#[test]
fn uri_looking_component_names_are_not_warned_about_before_3_2() {
    let (_temp, _graph, _ir, sink) = parse_documents(&[(
        "openapi.json",
        document(
            "3.1.0",
            json!({ "#x": header_key("X-A"), "a:b": header_key("X-B") }),
            json!({}),
        ),
    )]);
    assert!(sink.as_slice().is_empty(), "{:?}", sink.as_slice());
}

#[test]
fn uri_looking_component_names_cover_each_delimiter() {
    for (name, warned) in [
        ("a:b", true),
        ("a/b", true),
        ("#a", true),
        (".a", true),
        ("a.b", false),
        ("a#b", false),
    ] {
        assert_eq!(super::looks_like_uri_reference(name), warned, "{name}");
    }
}

#[test]
fn security_scheme_3_2_fields_are_read_and_checked() {
    let entry = document(
        "3.2.0",
        json!({
            "oauth": {
                "type": "oauth2",
                "oauth2MetadataUrl": "https://auth.example.test/.well-known/oauth-authorization-server",
                "deprecated": true,
                "flows": { "deviceAuthorization": {
                    "deviceAuthorizationUrl": "https://auth.example.test/device",
                    "tokenUrl": "https://auth.example.test/token",
                    "refreshUrl": "https://auth.example.test/refresh",
                    "scopes": { "device": "d" }
                } }
            },
            "insecure": {
                "type": "oauth2",
                "oauth2MetadataUrl": "http://auth.example.test/meta",
                "flows": { "clientCredentials": { "tokenUrl": "https://t", "scopes": {} } }
            },
            "relative": {
                "type": "oauth2",
                "oauth2MetadataUrl": "/meta",
                "flows": { "clientCredentials": { "tokenUrl": "https://t", "scopes": {} } }
            },
            "key": {
                "type": "apiKey", "in": "header", "name": "X-Key",
                "deprecated": "yes",
                "oauth2MetadataUrl": "https://auth.example.test/meta"
            },
            "plain": header_key("X-Plain")
        }),
        json!({}),
    );
    let (_temp, _graph, ir, sink) = parse_documents(&[("openapi.json", entry)]);
    let SecKind::OAuth2 {
        flows,
        metadata_url,
    } = &ir.security_schemes[0].kind
    else {
        panic!("oauth2 scheme");
    };
    assert_eq!(
        metadata_url.as_deref(),
        Some("https://auth.example.test/.well-known/oauth-authorization-server")
    );
    assert_eq!(
        flows.device_authorization,
        Some(OAuthFlow {
            authorization_url: None,
            device_authorization_url: Some("https://auth.example.test/device".to_owned()),
            token_url: Some("https://auth.example.test/token".to_owned()),
            refresh_url: Some("https://auth.example.test/refresh".to_owned()),
            scopes: vec![("device".to_owned(), "d".to_owned())],
        })
    );
    assert!(!flows.is_empty());
    assert_eq!(flows.declared_scopes(), ["device"]);
    assert!(matches!(
        &ir.security_schemes[1].kind,
        SecKind::OAuth2 {
            metadata_url: None,
            ..
        }
    ));
    assert!(matches!(
        &ir.security_schemes[2].kind,
        SecKind::OAuth2 {
            metadata_url: None,
            ..
        }
    ));
    assert_eq!(
        ir.security_schemes
            .iter()
            .map(|scheme| scheme.deprecated)
            .collect::<Vec<_>>(),
        [true, false, false, false, false]
    );
    let warnings = sink
        .as_slice()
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
        warnings,
        [
            (
                "OASTS2120",
                Severity::Warning,
                "/components/securitySchemes/insecure/oauth2MetadataUrl"
            ),
            (
                "OASTS2120",
                Severity::Warning,
                "/components/securitySchemes/relative/oauth2MetadataUrl"
            ),
            (
                "OASTS2120",
                Severity::Warning,
                "/components/securitySchemes/key/oauth2MetadataUrl"
            ),
            (
                "OASTS2120",
                Severity::Warning,
                "/components/securitySchemes/key/deprecated"
            ),
        ]
    );
}

#[test]
fn security_scheme_3_2_fields_are_ignored_before_3_2() {
    let entry = document(
        "3.1.0",
        json!({
            "oauth": {
                "type": "oauth2",
                "oauth2MetadataUrl": "https://auth.example.test/meta",
                "deprecated": true,
                "flows": {
                    "deviceAuthorization": {
                        "deviceAuthorizationUrl": "https://auth.example.test/device",
                        "tokenUrl": "https://auth.example.test/token",
                        "scopes": { "device": "d" }
                    },
                    "implicit": {
                        "authorizationUrl": "https://auth.example.test/authorize",
                        "deviceAuthorizationUrl": "not a url",
                        "scopes": {}
                    }
                }
            },
            "key": {
                "type": "apiKey", "in": "header", "name": "X-Key",
                "oauth2MetadataUrl": "https://auth.example.test/meta"
            }
        }),
        json!({}),
    );
    let (_temp, _graph, ir, sink) = parse_documents(&[("openapi.json", entry)]);
    let SecKind::OAuth2 {
        flows,
        metadata_url,
    } = &ir.security_schemes[0].kind
    else {
        panic!("oauth2 scheme");
    };
    assert_eq!(metadata_url, &None);
    assert_eq!(flows.device_authorization, None);
    assert_eq!(
        flows
            .implicit
            .as_ref()
            .and_then(|flow| flow.device_authorization_url.as_deref()),
        None
    );
    assert!(!ir.security_schemes[0].deprecated);
    let diagnostics = sink
        .as_slice()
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
        diagnostics,
        [
            (
                "OASTS5406",
                Severity::Error,
                "/components/securitySchemes/oauth/flows/deviceAuthorization"
            ),
            (
                "OASTS2201",
                Severity::Warning,
                "/components/securitySchemes/oauth/oauth2MetadataUrl"
            ),
            (
                "OASTS2201",
                Severity::Warning,
                "/components/securitySchemes/oauth/deprecated"
            ),
            (
                "OASTS2201",
                Severity::Warning,
                "/components/securitySchemes/key/oauth2MetadataUrl"
            ),
        ]
    );
}

#[test]
fn device_authorization_urls_are_required_and_checked() {
    let entry = document(
        "3.2.0",
        json!({
            "missing": {
                "type": "oauth2",
                "flows": { "deviceAuthorization": { "scopes": {} } }
            },
            "malformed": {
                "type": "oauth2",
                "flows": { "deviceAuthorization": {
                    "deviceAuthorizationUrl": "https://a b",
                    "tokenUrl": "https://auth.example.test/token",
                    "scopes": {}
                } }
            }
        }),
        operations(&[("op", json!([{ "missing": [] }, { "malformed": [] }]))]),
    );
    let (_temp, files, sink) = compile_documents(&[("openapi.json", entry)]);
    assert!(files.is_none());
    let messages = sink
        .as_slice()
        .iter()
        .map(|diagnostic| (diagnostic.code, diagnostic.message.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(
        messages,
        [
            (
                "OASTS5404",
                "deviceAuthorization flow requires deviceAuthorizationUrl"
            ),
            ("OASTS5404", "deviceAuthorization flow requires tokenUrl"),
            (
                "OASTS5405",
                "deviceAuthorization deviceAuthorizationUrl 'https://a b' is not an RFC 3986 URI-reference"
            ),
        ]
    );
}

#[test]
fn the_auth_provider_documents_metadata_and_deprecation() {
    let entry = document(
        "3.2.0",
        json!({
            "oauth": {
                "type": "oauth2",
                "oauth2MetadataUrl": "https://auth.example.test/meta",
                "deprecated": true,
                "flows": { "deviceAuthorization": {
                    "deviceAuthorizationUrl": "https://auth.example.test/device",
                    "tokenUrl": "https://auth.example.test/token",
                    "scopes": { "device": "d" }
                } }
            },
            "bearer": { "type": "http", "scheme": "bearer", "bearerFormat": "JWT", "deprecated": true },
            "key": { "type": "apiKey", "in": "header", "name": "X-Key", "deprecated": true },
            "current": { "type": "apiKey", "in": "header", "name": "X-Current", "deprecated": false }
        }),
        operations(&[(
            "op",
            json!([{ "oauth": ["device"] }, { "bearer": [] }, { "key": [] }, { "current": [] }]),
        )]),
    );
    let (_temp, files, sink) = compile_documents(&[("openapi.json", entry)]);
    let files = files.unwrap_or_else(|| panic!("{:?}", sink.as_slice()));
    let auth = auth_module(&files);
    let body = &auth[auth.find("export interface").expect("interface")..];
    assert_eq!(
        body,
        "export interface DocumentAuthProviders {\n  /**\n   * @remarks\n   * Authorization server metadata: https://auth.example.test/meta\n   * \n   * @deprecated This security scheme is deprecated.\n   */\n  oauth: AuthProvider<\"device\">;\n  /**\n   * @remarks\n   * Bearer token format: JWT\n   * \n   * @deprecated This security scheme is deprecated.\n   */\n  bearer: AuthProvider;\n  /**\n   * @deprecated This security scheme is deprecated.\n   */\n  key: AuthProvider;\n  current: AuthProvider;\n}\n"
    );
}

#[test]
fn webhook_and_callback_operations_resolve_uri_keys() {
    let key = "./schemes.json#/components/securitySchemes/partner";
    let mut entry = document(
        "3.2.0",
        json!({}),
        json!({
            "/subscribe": { "post": {
                "operationId": "subscribe",
                "callbacks": { "onEvent": { "{$request.body#/url}": { "post": {
                    "operationId": "onEvent",
                    "security": [{ key: [] }],
                    "responses": { "204": { "description": "ok" } }
                } } } },
                "responses": { "204": { "description": "ok" } }
            } }
        }),
    );
    entry["webhooks"] = json!({ "ping": { "post": {
        "operationId": "ping",
        "security": [{ key: [] }],
        "responses": { "204": { "description": "ok" } }
    } } });
    let schemes =
        json!({ "components": { "securitySchemes": { "partner": header_key("X-Partner") } } });
    let (_temp, _graph, ir, sink) =
        parse_documents(&[("openapi.json", entry), ("schemes.json", schemes)]);
    assert!(sink.as_slice().is_empty(), "{:?}", sink.as_slice());
    assert_eq!(scheme_names(&ir), ["partner"]);
    let callback = &ir.operations[0].callbacks[0].expressions[0].operations[0];
    assert_eq!(
        callback.security.as_deref(),
        Some(&[requirement(&[("partner", &[])])][..])
    );
    assert_eq!(
        ir.webhooks[0].operations[0].security.as_deref(),
        Some(&[requirement(&[("partner", &[])])][..])
    );
}

#[test]
fn schemes_outside_components_are_named_by_pointer_or_file() {
    let entry = document(
        "3.2.0",
        json!({}),
        operations(&[
            ("whole", json!([{ "./whole.json": [] }])),
            ("nested", json!([{ "./more.json#/nested/thing": [] }])),
            ("unnamed", json!([{ "./more.json#/": [] }])),
        ]),
    );
    let more = json!({ "nested": { "thing": header_key("X-Thing") }, "": header_key("X-Empty") });
    let (_temp, _graph, ir, sink) = parse_documents(&[
        ("openapi.json", entry),
        ("whole.json", header_key("X-Whole")),
        ("more.json", more),
    ]);
    assert!(sink.as_slice().is_empty(), "{:?}", sink.as_slice());
    assert_eq!(scheme_names(&ir), ["whole", "thing", "securityScheme"]);
}

#[test]
fn keys_naming_no_retrievable_scheme_load_nothing() {
    let mut entry = document(
        "3.2.0",
        json!({}),
        operations(&[(
            "odd",
            json!([{
                "urn:example:scheme": [],
                "#not-a-pointer": [],
                "#anchored": [],
                "https://ids.example.test/schema": [],
                "http://[": []
            }]),
        )]),
    );
    entry["components"]["schemas"] = json!({
        "Identified": { "$id": "https://ids.example.test/schema", "type": "object" },
        "Anchored": { "$anchor": "anchored", "type": "object" }
    });
    let temp = workspace(&[("openapi.json", entry)]);
    let (graph, sink) = graph(&temp);
    assert!(sink.as_slice().is_empty(), "{:?}", sink.as_slice());
    assert_eq!(graph.expect("graph").documents().len(), 1);
}

#[test]
fn a_uri_key_naming_a_malformed_document_fails_like_a_reference() {
    let entry = document(
        "3.2.0",
        json!({}),
        operations(&[("broken", json!([{ "./broken.json#/x": [] }]))]),
    );
    let temp = workspace(&[("openapi.json", entry)]);
    std::fs::write(temp.path().join("broken.json"), b"{ not json").expect("write");
    let (graph, sink) = graph(&temp);
    assert!(graph.is_none());
    assert_eq!(codes(&sink), [("OASTS2003", Severity::Error)]);
}

#[test]
fn additional_operations_resolve_uri_keys() {
    let entry = document(
        "3.2.0",
        json!({}),
        json!({ "/a": { "additionalOperations": { "COPY": {
            "operationId": "copy",
            "security": [{ "./schemes.json#/components/securitySchemes/partner": [] }],
            "responses": { "204": { "description": "ok" } }
        } } } }),
    );
    let schemes =
        json!({ "components": { "securitySchemes": { "partner": header_key("X-Partner") } } });
    let (_temp, graph, ir, sink) =
        parse_documents(&[("openapi.json", entry), ("schemes.json", schemes)]);
    assert!(sink.as_slice().is_empty(), "{:?}", sink.as_slice());
    assert_eq!(graph.documents().len(), 2);
    assert_eq!(
        operation_security(&ir, "copy"),
        [requirement(&[("partner", &[])])]
    );
}

#[test]
fn a_component_that_fails_to_parse_still_reserves_its_name() {
    let entry = document(
        "3.2.0",
        json!({ "partner": "not a scheme" }),
        operations(&[(
            "reached",
            json!([{ "./schemes.json#/components/securitySchemes/partner": [] }]),
        )]),
    );
    let schemes =
        json!({ "components": { "securitySchemes": { "partner": header_key("X-Partner") } } });
    let (_temp, _graph, ir, _sink) =
        parse_documents(&[("openapi.json", entry), ("schemes.json", schemes)]);
    assert_eq!(scheme_names(&ir), ["partner_1"]);
    assert_eq!(
        operation_security(&ir, "reached"),
        [requirement(&[("partner_1", &[])])]
    );
}

#[test]
fn a_uri_key_reaching_a_schema_reference_is_an_undeclared_scheme() {
    let mut entry = document(
        "3.2.0",
        json!({}),
        operations(&[("schema", json!([{ "#/components/schemas/Thing": [] }]))]),
    );
    entry["components"]["schemas"] = json!({ "Thing": { "$ref": "./a.json" } });
    // `b.json` resolves against the `$id` of the schema that references it; read from the file's own location, it names nothing.
    let schema = json!({
        "$id": "https://schemas.example.test/a.json",
        "type": "object",
        "properties": { "b": { "$ref": "b.json" } },
        "$defs": { "b": { "$id": "b.json", "type": "string" } }
    });
    let (_temp, files, sink) = compile_documents(&[("openapi.json", entry), ("a.json", schema)]);
    assert!(files.is_none());
    assert_eq!(codes(&sink), [("OASTS5402", Severity::Error)]);
}

#[test]
fn a_metadata_url_carrying_whitespace_is_ignored() {
    let flows = json!({ "clientCredentials": { "tokenUrl": "https://t", "scopes": {} } });
    let entry = document(
        "3.2.0",
        json!({
            "spaced": { "type": "oauth2", "oauth2MetadataUrl": "https://auth.example.test/a b", "flows": flows },
            "broken": { "type": "oauth2", "oauth2MetadataUrl": "https://auth.example.test/a\n@x", "flows": flows }
        }),
        json!({}),
    );
    let (_temp, _graph, ir, sink) = parse_documents(&[("openapi.json", entry)]);
    for scheme in &ir.security_schemes {
        assert!(matches!(
            &scheme.kind,
            SecKind::OAuth2 {
                metadata_url: None,
                ..
            }
        ));
    }
    assert_eq!(
        codes(&sink),
        [
            ("OASTS2120", Severity::Warning),
            ("OASTS2120", Severity::Warning)
        ]
    );
}

#[test]
fn a_uri_key_whose_reference_chain_ends_outside_a_scheme_is_an_undeclared_scheme() {
    let entry = document(
        "3.2.0",
        json!({}),
        operations(&[(
            "chained",
            json!([{ "./schemes.json#/components/securitySchemes/alias": [] }]),
        )]),
    );
    let schemes = json!({
        "openapi": "3.2.0",
        "components": { "securitySchemes": { "alias": { "$ref": "#/elsewhere" } } },
        "elsewhere": { "description": "not a scheme" }
    });
    let (_temp, files, sink) =
        compile_documents(&[("openapi.json", entry), ("schemes.json", schemes)]);
    assert!(files.is_none());
    assert_eq!(codes(&sink), [("OASTS5402", Severity::Error)]);
}

#[test]
fn a_uri_key_reaching_a_schema_property_named_security_schemes_is_an_undeclared_scheme() {
    let mut entry = document(
        "3.2.0",
        json!({}),
        operations(&[(
            "property",
            json!([{ "#/components/schemas/Cfg/properties/securitySchemes/x": [] }]),
        )]),
    );
    // `b.json` resolves against the `$id` of the schema it is written in; read from the entry document's own location, it names a file that does not exist.
    entry["components"]["schemas"] = json!({ "Cfg": {
        "$id": "https://schemas.example.test/cfg.json",
        "type": "object",
        "properties": { "securitySchemes": { "x": { "$ref": "b.json" } } },
        "$defs": { "b": { "$id": "b.json", "type": "string" } }
    } });
    let (_temp, files, sink) = compile_documents(&[("openapi.json", entry)]);
    assert!(files.is_none());
    assert_eq!(codes(&sink), [("OASTS5402", Severity::Error)]);
    assert_eq!(sink.worst_exit_code(), 1);
}

#[test]
fn a_reference_object_under_components_of_a_non_openapi_document_is_not_a_scheme() {
    let entry = document(
        "3.2.0",
        json!({}),
        operations(&[(
            "fragment",
            json!([{ "./schemes.json#/components/securitySchemes/partner": [] }]),
        )]),
    );
    let schemes = json!({ "components": { "securitySchemes": {
        "partner": { "$ref": "./more.json#/key" }
    } } });
    let more = json!({ "key": header_key("X-More") });
    let (_temp, graph, ir, sink) = parse_documents(&[
        ("openapi.json", entry),
        ("schemes.json", schemes),
        ("more.json", more),
    ]);
    assert!(sink.as_slice().is_empty(), "{:?}", sink.as_slice());
    assert_eq!(graph.documents().len(), 2);
    assert!(scheme_names(&ir).is_empty());
    assert_eq!(
        operation_security(&ir, "fragment"),
        [requirement(&[(
            "./schemes.json#/components/securitySchemes/partner",
            &[]
        )])]
    );
}

#[test]
fn a_uri_key_counts_toward_max_ref_depth_like_a_reference() {
    let entry = document(
        "3.2.0",
        json!({}),
        json!({ "/deep": { "$ref": "./paths.json#/item" } }),
    );
    let paths = json!({ "item": { "get": {
        "operationId": "deep",
        "security": [{ "./schemes.json#/key": [] }],
        "responses": { "204": { "description": "ok" } }
    } } });
    let schemes = json!({ "key": header_key("X-Key") });
    let documents = [
        ("openapi.json", entry),
        ("paths.json", paths),
        ("schemes.json", schemes),
    ];

    let shallow = workspace_with_limits(&documents, json!({ "maxRefDepth": 1 }));
    let (loaded, sink) = graph(&shallow);
    assert!(loaded.is_none());
    let [diagnostic] = sink.as_slice() else {
        panic!("{:?}", sink.as_slice());
    };
    assert_eq!(diagnostic.code, "OASTS2014");
    assert!(
        diagnostic
            .source_id
            .as_deref()
            .is_some_and(|source| source.ends_with("schemes.json")),
        "{diagnostic:?}"
    );

    let deep_enough = workspace_with_limits(&documents, json!({ "maxRefDepth": 2 }));
    let (loaded, sink) = graph(&deep_enough);
    assert!(sink.as_slice().is_empty(), "{:?}", sink.as_slice());
    assert_eq!(loaded.expect("graph").documents().len(), 3);
}

#[test]
fn a_uri_key_reaching_a_reference_inside_a_component_scheme_is_an_undeclared_scheme() {
    let entry = document(
        "3.2.0",
        json!({
            "partner": {
                "type": "apiKey",
                "in": "header",
                "name": "X-Partner",
                "x-ext": { "$ref": "#/components/securitySchemes/other" }
            },
            "other": header_key("X-Other")
        }),
        operations(&[(
            "nested",
            json!([{ "#/components/securitySchemes/partner/x-ext": [] }]),
        )]),
    );
    let (_temp, files, sink) = compile_documents(&[("openapi.json", entry)]);
    assert!(files.is_none());
    assert_eq!(codes(&sink), [("OASTS5402", Severity::Error)]);
}

#[test]
fn a_reference_object_with_a_type_outside_a_component_is_not_a_scheme() {
    let entry = document(
        "3.2.0",
        json!({}),
        operations(&[(
            "sibling",
            json!([{ "./frag.json#/x-ext/notAComponent": [] }]),
        )]),
    );
    // A Reference Object's other members are ignored, so the `type` beside `$ref` does not make it a scheme.
    let fragment = json!({ "x-ext": { "notAComponent": {
        "$ref": "./target.json",
        "type": "apiKey",
        "in": "header",
        "name": "X-Sibling"
    } } });
    let target = header_key("X-Target");
    let (_temp, graph, ir, sink) = parse_documents(&[
        ("openapi.json", entry),
        ("frag.json", fragment),
        ("target.json", target),
    ]);
    assert!(sink.as_slice().is_empty(), "{:?}", sink.as_slice());
    assert_eq!(graph.documents().len(), 2);
    assert!(scheme_names(&ir).is_empty());
    assert_eq!(
        operation_security(&ir, "sibling"),
        [requirement(&[("./frag.json#/x-ext/notAComponent", &[])])]
    );
}

#[test]
fn a_webhook_named_examples_resolves_uri_keys() {
    let key = "./schemes.json#/components/securitySchemes/partner";
    let mut entry = document("3.2.0", json!({}), json!({}));
    entry["webhooks"] = json!({ "examples": { "post": {
        "operationId": "examples",
        "security": [{ key: [] }],
        "responses": { "204": { "description": "ok" } }
    } } });
    let schemes =
        json!({ "components": { "securitySchemes": { "partner": header_key("X-Partner") } } });
    let (_temp, _graph, ir, sink) =
        parse_documents(&[("openapi.json", entry), ("schemes.json", schemes)]);
    assert!(sink.as_slice().is_empty(), "{:?}", sink.as_slice());
    assert_eq!(scheme_names(&ir), ["partner"]);
    assert_eq!(
        ir.webhooks[0].operations[0].security.as_deref(),
        Some(&[requirement(&[("partner", &[])])][..])
    );
}

#[test]
fn a_uri_key_naming_a_read_document_by_its_self_follows_the_scheme_reference() {
    let mut entry = document(
        "3.2.0",
        json!({}),
        operations(&[(
            "partner",
            json!([{ "lib/shared#/components/securitySchemes/partner": [] }]),
        )]),
    );
    entry["components"]["schemas"] =
        json!({ "Pet": { "$ref": "./shared.json#/components/schemas/Pet" } });
    let shared = json!({
        "openapi": "3.2.0",
        "$self": "lib/shared",
        "info": { "title": "shared", "version": "1" },
        "components": {
            "schemas": { "Pet": { "type": "string" } },
            "securitySchemes": {
                "partner": { "$ref": "../schemes.json#/components/securitySchemes/partner" }
            }
        }
    });
    let schemes =
        json!({ "components": { "securitySchemes": { "partner": header_key("X-Partner") } } });
    let (_temp, graph, ir, sink) = parse_documents(&[
        ("openapi.json", entry),
        ("shared.json", shared),
        ("schemes.json", schemes),
    ]);
    assert!(sink.as_slice().is_empty(), "{:?}", sink.as_slice());
    assert_eq!(graph.documents().len(), 3);
    assert_eq!(scheme_names(&ir), ["partner"]);
    assert_eq!(
        operation_security(&ir, "partner"),
        [requirement(&[("partner", &[])])]
    );
}

#[test]
fn a_uri_key_naming_a_document_by_a_self_read_later_follows_the_scheme_reference() {
    let mut entry = document("3.2.0", json!({}), operations(&[("plain", json!([]))]));
    entry["$self"] = json!("api/openapi");
    entry["security"] = json!([{ "shared#/components/securitySchemes/partner": [] }]);
    entry["components"]["schemas"] =
        json!({ "Animal": { "$ref": "../shared.json#/components/schemas/Pet" } });
    let shared = json!({
        "openapi": "3.2.0",
        "$self": "api/shared",
        "info": { "title": "shared", "version": "1" },
        "components": {
            "schemas": { "Pet": { "type": "string" } },
            "securitySchemes": {
                "partner": { "$ref": "../schemes.json#/components/securitySchemes/partner" }
            }
        }
    });
    let schemes =
        json!({ "components": { "securitySchemes": { "partner": header_key("X-Partner") } } });
    let (_temp, graph, ir, sink) = parse_documents(&[
        ("openapi.json", entry),
        ("shared.json", shared),
        ("schemes.json", schemes),
    ]);
    assert!(sink.as_slice().is_empty(), "{:?}", sink.as_slice());
    assert_eq!(graph.documents().len(), 3);
    assert_eq!(scheme_names(&ir), ["partner"]);
    assert_eq!(ir.root_security, [requirement(&[("partner", &[])])]);
}

#[test]
fn a_webhook_named_value_resolves_uri_keys() {
    let key = "./schemes.json#/components/securitySchemes/partner";
    let mut entry = document("3.2.0", json!({}), json!({}));
    entry["webhooks"] = json!({ "value": { "post": {
        "operationId": "value",
        "security": [{ key: [] }],
        "responses": { "204": { "description": "ok" } }
    } } });
    let schemes =
        json!({ "components": { "securitySchemes": { "partner": header_key("X-Partner") } } });
    let (_temp, _graph, ir, sink) =
        parse_documents(&[("openapi.json", entry), ("schemes.json", schemes)]);
    assert!(sink.as_slice().is_empty(), "{:?}", sink.as_slice());
    assert_eq!(scheme_names(&ir), ["partner"]);
    assert_eq!(
        ir.webhooks[0].operations[0].security.as_deref(),
        Some(&[requirement(&[("partner", &[])])][..])
    );
}

#[test]
fn an_example_named_after_a_method_reads_no_uri_keys() {
    let key = "https://schemes.example.test/schemes.json#/components/securitySchemes/partner";
    let mut entry = document("3.2.0", json!({}), json!({}));
    entry["components"]["examples"] = json!({ "get": {
        "dataValue": 1,
        "security": [{ key: [] }]
    } });
    let (_temp, _graph, ir, sink) = parse_documents(&[("openapi.json", entry)]);
    assert!(sink.as_slice().is_empty(), "{:?}", sink.as_slice());
    assert_eq!(scheme_names(&ir), Vec::<&str>::new());
}

#[test]
fn an_https_key_naming_a_self_read_later_is_retrieved() {
    let mut entry = document("3.2.0", json!({}), operations(&[("plain", json!([]))]));
    entry["security"] =
        json!([{ "https://schemes.example.test/shared#/components/securitySchemes/partner": [] }]);
    entry["components"]["schemas"] =
        json!({ "Animal": { "$ref": "./shared.json#/components/schemas/Pet" } });
    let shared = json!({
        "openapi": "3.2.0",
        "$self": "https://schemes.example.test/shared",
        "info": { "title": "shared", "version": "1" },
        "components": {
            "schemas": { "Pet": { "type": "string" } },
            "securitySchemes": { "partner": header_key("X-Partner") }
        }
    });
    let temp = workspace(&[("openapi.json", entry), ("shared.json", shared)]);
    let (graph, sink) = graph(&temp);
    assert!(graph.is_none());
    assert_eq!(
        sink.as_slice()
            .iter()
            .map(|diagnostic| (diagnostic.code, diagnostic.json_pointer.as_deref()))
            .collect::<Vec<_>>(),
        [(
            "OASTS2021",
            Some(
                "/security/0/https:~1~1schemes.example.test~1shared#~1components~1securitySchemes~1partner"
            )
        )]
    );
}
