//! A referenced Swagger 2.0 document reports only the conversion problems of what the graph reads.

use super::loading::{load, reported};
use crate::diag::Severity;

#[test]
fn a_referenced_swagger_2_0_document_reports_only_the_problems_of_what_the_graph_reads() {
    let entry = "openapi: 3.0.3
info: {title: t, version: '1'}
paths: {}
components:
  schemas:
    Pet: {$ref: 'defs.yaml#/definitions/A'}
";
    let defs = "swagger: '2.0'
info: {title: d, version: '1'}
consumes: [application/xml]
paths:
  /unread:
    get:
      parameters: [{name: c, in: cookie, type: string}]
      responses: {'200': {description: ok}}
definitions:
  A: {type: object, properties: {m: {$ref: '#/definitions/Missing'}}}
  B: {type: [string, integer]}
";

    let (graph, diagnostics) = load(&[("entry.yaml", entry), ("defs.yaml", defs)]);

    assert!(graph.is_some());
    assert_eq!(
        reported(&diagnostics),
        [(
            "OASTS2005",
            Severity::Error,
            "JSON Pointer '/definitions/Missing' does not resolve",
            Some("workspace/defs.yaml"),
            Some("/definitions/Missing"),
        )]
    );
}

#[test]
fn a_referenced_document_keeps_a_problem_one_of_the_constructs_raising_it_is_read_in() {
    let entry = "openapi: 3.0.3
info: {title: t, version: '1'}
paths:
  /b: {$ref: 'swagger.yaml#/paths/~1b'}
";
    let swagger = "swagger: '2.0'
info: {title: s, version: '1'}
consumes: [application/json, 5]
paths:
  /a:
    post:
      parameters: [{name: x, in: body, schema: {}}]
      responses: {'200': {description: ok}}
  /b:
    post:
      parameters: [{name: x, in: body, schema: {}}]
      responses: {'200': {description: ok}}
";

    let (graph, diagnostics) = load(&[("entry.yaml", entry), ("swagger.yaml", swagger)]);

    assert!(graph.is_some());
    assert_eq!(
        reported(&diagnostics),
        [(
            "OASTS2102",
            Severity::Error,
            "'consumes' must be a list of media type strings; the entry is ignored",
            Some("workspace/swagger.yaml"),
            Some("/consumes/1"),
        )]
    );
}
