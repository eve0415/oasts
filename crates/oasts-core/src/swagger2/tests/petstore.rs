//! The official Swagger 2.0 petstore example (`examples/v2.0/yaml/petstore.yaml` in `OAI/OpenAPI-Specification` at tag `3.1.1`) against the OpenAPI 3.0.4 document it converts to.

use serde_json::Value;

use crate::swagger2::tests::converted;
use crate::yaml::parse_yaml_value;

/// The example byte for byte.
const PETSTORE: &str = r#"swagger: "2.0"
info:
  version: 1.0.0
  title: Swagger Petstore
  license:
    name: MIT
host: petstore.swagger.io
basePath: /v1
schemes:
  - http
consumes:
  - application/json
produces:
  - application/json
paths:
  /pets:
    get:
      summary: List all pets
      operationId: listPets
      tags:
        - pets
      parameters:
        - name: limit
          in: query
          description: How many items to return at one time (max 100)
          required: false
          type: integer
          format: int32
      responses:
        "200":
          description: A paged array of pets
          headers:
            x-next:
              type: string
              description: A link to the next page of responses
          schema:
            $ref: '#/definitions/Pets'
        default:
          description: unexpected error
          schema:
            $ref: '#/definitions/Error'
    post:
      summary: Create a pet
      operationId: createPets
      tags:
        - pets
      responses:
        "201":
          description: Null response
        default:
          description: unexpected error
          schema:
            $ref: '#/definitions/Error'
  /pets/{petId}:
    get:
      summary: Info for a specific pet
      operationId: showPetById
      tags:
        - pets
      parameters:
        - name: petId
          in: path
          required: true
          description: The id of the pet to retrieve
          type: string
      responses:
        "200":
          description: Expected response to a valid request
          schema:
            $ref: '#/definitions/Pets'
        default:
          description: unexpected error
          schema:
            $ref: '#/definitions/Error'
definitions:
  Pet:
    type: "object"
    required:
      - id
      - name
    properties:
      id:
        type: integer
        format: int64
      name:
        type: string
      tag:
        type: string
  Pets:
    type: array
    items:
      $ref: '#/definitions/Pet'
  Error:
    type: "object"
    required:
      - code
      - message
    properties:
      code:
        type: integer
        format: int32
      message:
        type: string
"#;

/// The converted document, with `servers` where `host` stood, a header's `schema` where its `type` stood, a response's `content` where its `schema` stood, and `components` where `definitions` stood.
const CONVERTED: &str = r#"openapi: "3.0.4"
info:
  version: 1.0.0
  title: Swagger Petstore
  license:
    name: MIT
servers:
  - url: http://petstore.swagger.io/v1
paths:
  /pets:
    get:
      summary: List all pets
      operationId: listPets
      tags:
        - pets
      parameters:
        - name: limit
          in: query
          description: How many items to return at one time (max 100)
          required: false
          schema:
            type: integer
            format: int32
      responses:
        "200":
          description: A paged array of pets
          headers:
            x-next:
              schema:
                type: string
              description: A link to the next page of responses
          content:
            application/json:
              schema:
                $ref: '#/components/schemas/Pets'
        default:
          description: unexpected error
          content:
            application/json:
              schema:
                $ref: '#/components/schemas/Error'
    post:
      summary: Create a pet
      operationId: createPets
      tags:
        - pets
      responses:
        "201":
          description: Null response
        default:
          description: unexpected error
          content:
            application/json:
              schema:
                $ref: '#/components/schemas/Error'
  /pets/{petId}:
    get:
      summary: Info for a specific pet
      operationId: showPetById
      tags:
        - pets
      parameters:
        - name: petId
          in: path
          required: true
          description: The id of the pet to retrieve
          schema:
            type: string
      responses:
        "200":
          description: Expected response to a valid request
          content:
            application/json:
              schema:
                $ref: '#/components/schemas/Pets'
        default:
          description: unexpected error
          content:
            application/json:
              schema:
                $ref: '#/components/schemas/Error'
components:
  schemas:
    Pet:
      type: object
      required:
        - id
        - name
      properties:
        id:
          type: integer
          format: int64
        name:
          type: string
        tag:
          type: string
    Pets:
      type: array
      items:
        $ref: '#/components/schemas/Pet'
    Error:
      type: object
      required:
        - code
        - message
      properties:
        code:
          type: integer
          format: int32
        message:
          type: string
"#;

fn parsed(source: &str) -> Value {
    parse_yaml_value(source).expect("the petstore documents are valid YAML")
}

fn text(value: &Value) -> String {
    serde_json::to_string(value).expect("serializes")
}

#[test]
fn the_petstore_example_converts_to_the_expected_paths_and_components() {
    let conversion = converted(parsed(PETSTORE));
    let expected = parsed(CONVERTED);

    for key in ["paths", "components"] {
        assert_eq!(conversion.value[key], expected[key], "{key}");
        assert_eq!(text(&conversion.value[key]), text(&expected[key]), "{key}");
    }
    assert!(conversion.diagnostics.is_empty());
    let origin = |pointer: &str| conversion.reverse.origin(pointer).into_owned();
    assert_eq!(
        origin("/paths/~1pets/get/parameters/0/schema"),
        "/paths/~1pets/get/parameters/0"
    );
    assert_eq!(
        origin("/paths/~1pets/get/responses/200/content/application~1json/schema"),
        "/paths/~1pets/get/responses/200/schema"
    );
    assert_eq!(
        origin("/paths/~1pets/get/responses/200/headers/x-next/schema"),
        "/paths/~1pets/get/responses/200/headers/x-next"
    );
    assert_eq!(origin("/components/schemas/Pets"), "/definitions/Pets");
}
