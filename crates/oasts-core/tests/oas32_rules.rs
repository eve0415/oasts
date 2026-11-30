//! The OpenAPI 3.2 rule changes as the public pipeline applies them to `fixtures/rules-3.2`: the
//! parameter descriptors a 3.2 document gets where `allowReserved` now reaches path and cookie
//! parameters, and the multipart response plan its Encoding Objects now shape.

use std::path::Path;

use oasts_core::config::load_config;
use oasts_core::diag::{DiagnosticSink, Severity};
use oasts_core::inputs::InputRecorder;
use oasts_core::pipeline::compile;
use oasts_core::source::FetcherHandle;

fn compiled_client_module(operation: &str) -> String {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/rules-3.2");
    let workspace =
        load_config(Some(&directory.join("oasts.yaml")), &directory).expect("config should load");
    let spec = workspace.specs.into_iter().next().expect("one spec");
    let mut sink = DiagnosticSink::new();
    let files = compile(
        &spec.config,
        FetcherHandle::None,
        true,
        &mut InputRecorder::off(),
        &mut sink,
    )
    .expect("the fixture compiles");
    assert!(
        sink.as_slice()
            .iter()
            .all(|diagnostic| diagnostic.severity != Severity::Error),
        "{:#?}",
        sink.as_slice()
    );
    let path = format!("client/operations/{operation}.ts");
    files
        .into_iter()
        .find(|file| file.relative_path == path)
        .map(|file| file.content)
        .expect("the operation module is emitted")
}

#[test]
fn allow_reserved_reaches_path_and_cookie_descriptors() {
    let module = compiled_client_module("getpet");
    for expected in [
        "{ name: \"petId\", location: \"path\", required: true, serialize: serializePathSimple, allowReserved: true }",
        "{ name: \"session\", location: \"cookie\", required: false, serialize: serializeCookieForm, allowReserved: true }",
    ] {
        assert!(
            module.contains(expected),
            "missing {expected:?} in:\n{module}"
        );
    }
}

#[test]
fn response_encodings_shape_the_multipart_decoder() {
    let module = compiled_client_module("getalbum");
    let expected = "plan: { parts: [{ name: \"caption\", payload: \"text\", repeated: false }, { name: \"rating\", payload: \"json\", repeated: false }, { name: \"grid\", payload: \"json\", repeated: true }], additional: { payload: \"wire\", repeated: false } }";
    assert!(
        module.contains(expected),
        "missing {expected:?} in:\n{module}"
    );
}
