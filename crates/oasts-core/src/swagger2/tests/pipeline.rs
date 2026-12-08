//! A converted entry compiled end to end reports every diagnostic, and shows every source, at the Swagger 2.0 node the user wrote.

use serde_json::{Value, json};

use crate::diag::{Diagnostic, Severity};
use crate::pipeline::{InMemoryCompilation, compile_in_memory};

const SOURCE: &str = "workspace/openapi.yaml";

fn compile(document: &str, artifacts: Value) -> Result<InMemoryCompilation, Vec<Diagnostic>> {
    let mut config = json!({
        "schemaVersion": 1,
        "input": { "path": "openapi.yaml" },
        "output": "generated",
        "typescript": { "tsconfig": "off" },
        "artifacts": artifacts,
    });
    if config["artifacts"]["client"] == json!(true) {
        config["validation"] = json!({ "engine": "generated", "request": true, "response": true });
    }
    compile_in_memory(
        document.as_bytes(),
        &serde_json::to_vec(&config).expect("the config serializes"),
    )
}

fn types_only() -> Value {
    json!({ "types": true })
}

fn with_client() -> Value {
    json!({ "types": true, "client": true, "validators": true })
}

/// Every diagnostic about the document, as code, severity, message and pointer.
fn reported(diagnostics: &[Diagnostic]) -> Vec<(&str, Severity, &str, Option<&str>)> {
    diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.source_id.as_deref() == Some(SOURCE))
        .map(|diagnostic| {
            (
                diagnostic.code,
                diagnostic.severity,
                diagnostic.message.as_str(),
                diagnostic.json_pointer.as_deref(),
            )
        })
        .collect()
}

fn file<'a>(compilation: &'a InMemoryCompilation, path: &str) -> &'a str {
    compilation
        .files
        .iter()
        .find(|file| file.relative_path == path)
        .map(|file| file.content.as_str())
        .expect("the compile emits the file")
}

#[test]
fn a_parse_error_after_a_removed_body_names_the_parameter_as_written() {
    // The body parameter becomes the request body, so the query parameter is index 0 of the converted list and index 1 of the written one.
    let diagnostics = compile(
        "swagger: '2.0'
info: {title: t, version: '1'}
paths:
  /a:
    post:
      operationId: postA
      parameters:
        - {name: b, in: body, schema: {type: string}}
        - {name: 5, in: query, type: string}
      responses: {'200': {description: ok}}
",
        types_only(),
    )
    .expect_err("a parameter without a string name stops the compile");

    assert_eq!(
        reported(&diagnostics),
        [(
            "OASTS2102",
            Severity::Error,
            "parameter.name must be a string",
            Some("/paths/~1a/post/parameters/1"),
        )]
    );
}

#[test]
fn a_parse_warning_on_a_document_that_compiles_names_the_parameter_as_written() {
    let compilation = compile(
        "swagger: '2.0'
info: {title: t, version: '1'}
paths:
  /a:
    post:
      operationId: postA
      parameters:
        - {name: b, in: body, schema: {type: string}}
        - {name: x-trace, in: header, type: string}
        - {name: Accept, in: header, type: string}
      responses: {'200': {description: ok}}
",
        types_only(),
    )
    .expect("a reserved header is only a warning");

    assert_eq!(
        reported(&compilation.diagnostics),
        [(
            "OASTS2113",
            Severity::Warning,
            "header parameter 'Accept' is ignored because OpenAPI reserves Accept, Content-Type, and Authorization",
            Some("/paths/~1a/post/parameters/2"),
        )]
    );
}

#[test]
fn a_name_collision_names_both_definitions_as_written() {
    let diagnostics = compile(
        "swagger: '2.0'
info: {title: t, version: '1'}
paths:
  /a:
    get:
      operationId: getA
      responses:
        '200': {description: ok, schema: {$ref: '#/definitions/pet'}}
        '201': {description: ok, schema: {$ref: '#/definitions/Pet'}}
definitions:
  pet: {type: string}
  Pet: {type: integer}
",
        types_only(),
    )
    .expect_err("two definitions allocating one name stop the compile");

    assert_eq!(
        reported(&diagnostics),
        [(
            "OASTS3002",
            Severity::Error,
            "schema name collision: 'Pet' allocated at workspace/openapi.yaml#/definitions/pet and workspace/openapi.yaml#/definitions/Pet",
            Some("/definitions/Pet"),
        )]
    );
}

#[test]
fn an_oauth_flow_diagnostic_names_the_security_definition() {
    let diagnostics = compile(
        "swagger: '2.0'
info: {title: t, version: '1'}
securityDefinitions:
  auth: {type: oauth2, flow: implicit, authorizationUrl: 'not a uri', scopes: {}}
security: [{auth: []}]
paths:
  /a:
    get:
      operationId: getA
      responses: {'200': {description: ok}}
",
        with_client(),
    )
    .expect_err("a malformed flow URL stops the client");

    assert_eq!(
        reported(&diagnostics),
        [(
            "OASTS5405",
            Severity::Error,
            "implicit authorizationUrl 'not a uri' is not an RFC 3986 URI-reference",
            Some("/securityDefinitions/auth"),
        )]
    );
}

#[test]
fn a_warning_on_a_schema_copied_under_two_media_is_reported_once() {
    let compilation = compile(
        "swagger: '2.0'
info: {title: t, version: '1'}
paths:
  /a:
    get:
      operationId: getA
      produces: [application/json, application/vnd.x+json]
      responses:
        '200':
          description: ok
          schema: {type: object, discriminator: kind, properties: {kind: {type: string}}}
",
        types_only(),
    )
    .expect("a discriminator without oneOf is only a warning");

    assert_eq!(
        reported(&compilation.diagnostics),
        [(
            "OASTS2222",
            Severity::Warning,
            "'discriminator' without 'oneOf' or 'anyOf' is valid but generates no union; schemas extending this one through 'allOf' stay intersections and the discriminator is ignored",
            Some("/paths/~1a/get/responses/200/schema/discriminator"),
        )]
    );
}

#[test]
fn a_conversion_diagnostic_keeps_the_pointer_it_was_raised_at() {
    // `q1` is index 1 as written and index 0 once converted; read again through the map, its index-1 pointer would land on `q2`.
    let compilation = compile(
        "swagger: '2.0'
info: {title: t, version: '1'}
paths:
  /a:
    post:
      operationId: postA
      parameters:
        - {name: b, in: body, schema: {type: string}}
        - {name: q1, in: query, type: array, items: {type: string}, collectionFormat: tsv}
        - {name: q2, in: query, type: string}
      responses: {'200': {description: ok}}
",
        types_only(),
    )
    .expect("an inexpressible collectionFormat is only a warning");

    assert_eq!(
        reported(&compilation.diagnostics),
        [(
            "OASTS2311",
            Severity::Warning,
            "parameter 'q1' uses collectionFormat 'tsv', which OpenAPI 3.0 cannot express on a query parameter; it becomes a string the caller serializes",
            Some("/paths/~1a/post/parameters/1/collectionFormat"),
        )]
    );
}

#[test]
fn a_diagnostic_about_no_document_is_left_as_it_is() {
    let compilation = compile(
        "swagger: '2.0'
info: {title: t, version: '1'}
paths: {}
definitions:
  A: {type: string}
",
        types_only(),
    )
    .expect("pruning everything is only a warning");

    assert_eq!(
        compilation
            .diagnostics
            .iter()
            .map(|diagnostic| (
                diagnostic.code,
                diagnostic.source_id.as_deref(),
                diagnostic.json_pointer.as_deref()
            ))
            .collect::<Vec<_>>(),
        [("OASTS2107", None, None)]
    );
}

#[test]
fn source_comments_name_the_nodes_as_written() {
    let compilation = compile(
        "swagger: '2.0'
info: {title: t, version: '1'}
paths:
  /a:
    get:
      operationId: getA
      responses: {'200': {description: ok, schema: {$ref: '#/definitions/A'}}}
definitions:
  A: {type: object, properties: {id: {type: string}}}
",
        types_only(),
    )
    .expect("the document compiles");

    let sources = |path| {
        file(&compilation, path)
            .lines()
            .filter(|line| line.starts_with("// Source: "))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        sources("types/components/a.ts"),
        ["// Source: workspace/openapi.yaml#/definitions/A"]
    );
    assert_eq!(
        sources("types/operations/geta.ts"),
        [
            "// Source: workspace/openapi.yaml#/paths/~1a/get",
            "// Source: workspace/openapi.yaml#/paths/~1a/get/responses/200",
            "// Source: workspace/openapi.yaml#/paths/~1a/get",
        ]
    );
}

/// A response schema large enough that validation moves its property into a named helper.
fn large_item_schema() -> String {
    let properties = (0..120)
        .map(|index| {
            format!("p{index}: {{type: string, minLength: 1, maxLength: 9, pattern: '^a'}}")
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "{{type: object, properties: {{item: {{type: object, properties: {{{properties}}}}}}}}}"
    )
}

/// The names of the validator helpers a file declares, which carry a digest of the schema's position.
fn helper_names(content: &str) -> Vec<&str> {
    content
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("function validate"))
        .filter_map(|rest| rest.split('(').next())
        .collect()
}

#[test]
fn validator_helpers_are_named_by_the_position_in_the_converted_tree() {
    let schema = large_item_schema();
    let swagger = compile(
        &format!(
            "swagger: '2.0'
info: {{title: t, version: '1'}}
paths:
  /a:
    get:
      operationId: getA
      produces: [application/json, application/vnd.x+json]
      responses:
        '200': {{description: ok, schema: {schema}}}
"
        ),
        with_client(),
    )
    .expect("the document compiles");
    let openapi = compile(
        &format!(
            "openapi: 3.0.4
info: {{title: t, version: '1'}}
paths:
  /a:
    get:
      operationId: getA
      responses:
        '200':
          description: ok
          content:
            application/json: {{schema: {schema}}}
            application/vnd.x+json: {{schema: {schema}}}
"
        ),
        with_client(),
    )
    .expect("the document compiles");

    let converted = file(&swagger, "validators/operations/geta.ts");
    let names = helper_names(converted);
    assert_eq!(names.len(), 8);
    assert_eq!(
        names
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        names.len()
    );
    assert_eq!(
        names,
        helper_names(file(&openapi, "validators/operations/geta.ts"))
    );
}

/// The lines of a file naming a runtime source pointer.
fn pointer_lines<'a>(compilation: &'a InMemoryCompilation, path: &str) -> Vec<&'a str> {
    file(compilation, path)
        .lines()
        .filter(|line| line.contains("jsonPointer: "))
        .map(str::trim)
        .collect()
}

#[test]
fn runtime_source_pointers_name_the_nodes_as_written() {
    let config = json!({
        "schemaVersion": 1,
        "input": { "path": "openapi.yaml" },
        "output": "generated",
        "typescript": { "tsconfig": "off" },
        "artifacts": { "types": true, "client": true, "msw": true },
        "client": { "authEnforcement": "types", "baseUrl": { "source": "runtime" } },
        "types": { "dateTime": "date" },
        "validation": { "engine": "off", "unchecked": "allow" },
    });
    // The form field leaves the parameter list, so the path parameter is index 1 as written and index 0 once converted; the date-time property lives under `definitions`.
    let compilation = compile_in_memory(
        "swagger: '2.0'
info: {title: t, version: '1'}
paths:
  /a/{id}:
    post:
      operationId: postA
      consumes: [multipart/form-data]
      parameters:
        - {name: note, in: formData, type: integer}
        - {name: id, in: path, required: true, type: integer}
      responses: {'200': {description: ok, schema: {$ref: '#/definitions/Event'}}}
definitions:
  Event: {type: object, properties: {at: {type: string, format: date-time}}}
"
        .as_bytes(),
        &serde_json::to_vec(&config).expect("the config serializes"),
    )
    .expect("the document compiles");

    assert_eq!(
        pointer_lines(&compilation, "client/transform/components/event.ts"),
        [
            r#"const P0 = { logicalSourceId: "workspace/openapi.yaml", jsonPointer: "/definitions/Event/properties/at" };"#
        ]
    );
    assert_eq!(
        pointer_lines(&compilation, "msw/handlers/posta.ts"),
        [
            r#"const requestBody: RequestBodyDescriptor & { readonly required: false } = { required: false, discriminated: false, sourcePointer: { logicalSourceId: "workspace/openapi.yaml", jsonPointer: "/paths/~1a~1{id}/post" }, media: ["#,
            r#"{ media: "multipart/form-data", kind: "multipart", sourcePointer: { logicalSourceId: "workspace/openapi.yaml", jsonPointer: "/paths/~1a~1{id}/post" }, fields: ["#,
            r#"{ name: "note", required: false, sourcePointer: { logicalSourceId: "workspace/openapi.yaml", jsonPointer: "/paths/~1a~1{id}/post/parameters/0" }, repeated: false, payload: "text", scalar: "number", contentType: { kind: "fixed", value: "text/plain" }, filename: false },"#,
            r#"sourcePointer: { logicalSourceId: "workspace/openapi.yaml", jsonPointer: "/paths/~1a~1{id}/post/parameters/1" },"#,
        ]
    );
}

#[test]
fn a_file_response_under_an_xml_media_compiles_as_binary() {
    let compilation = compile(
        "swagger: '2.0'
info: {title: t, version: '1'}
paths:
  /photo:
    get:
      operationId: getPhoto
      produces: [application/json, text/xml]
      responses: {'200': {description: a file, schema: {type: file}}}
",
        with_client(),
    )
    .expect("a binary schema under an XML media compiles");

    // The 3.0 client reads XML whose schema needs no structural mapping as binary, so OASTS5201 does not apply.
    assert_eq!(reported(&compilation.diagnostics), []);
    let operation = file(&compilation, "client/operations/getphoto.ts");
    assert_eq!(
        operation
            .lines()
            .filter(|line| line.contains("accept:") || line.contains("media: ["))
            .collect::<Vec<_>>(),
        [
            r#"  accept: "text/xml","#,
            r#"    { match: "200", kind: "exact", status: 200, bodyless: false, media: [["text/xml", "binary"]], hasContentTypeDiscriminant: false },"#,
        ]
    );
}
