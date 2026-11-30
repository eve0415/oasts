import assert from "node:assert/strict";
import { describe, test } from "node:test";

import { getResponse, http, HttpResponse, type HttpHandler } from "msw";

import {
  methodHandler,
  pathTemplateHandler,
  projectParameter,
  projectQuerystring,
  type QuerystringDescriptor,
  type ParameterHelper,
  type ParameterShape,
  type ProjectedValue,
  type PathTemplate,
  type ProjectionContext,
} from "../msw-project.ts";
import { OastsHandlerError } from "../msw-runtime.ts";
import {
  serializeContentJsonHeader,
  serializeContentJsonPath,
  encodeFormUrlencodedBody,
  serializeContentJsonQuery,
  serializeCookieForm,
  serializeCookieStyle,
  serializeHeaderSimple,
  serializeHeaderSimpleExplode,
  serializePathLabel,
  serializePathLabelExplode,
  serializePathMatrix,
  serializePathMatrixExplode,
  serializePathSimple,
  serializePathSimpleExplode,
  serializeQueryDeepObject,
  serializeQueryDeepObjectExtended,
  serializeQueryForm,
  serializeQueryFormExplode,
  serializeQueryPipeDelimited,
  serializeQueryPipeDelimitedObject,
  serializeQuerySpaceDelimited,
  serializeQuerySpaceDelimitedObject,
} from "../serialize.ts";
import { jsonQuerystring, textQuerystring } from "../transport.ts";

const SOURCE_POINTER = {
  logicalSourceId: "$single",
  jsonPointer: "/paths/~1items~1{p}/get/parameters/0",
} as const;
const PATH_TEMPLATE = [[{ literal: "items" }], [{ parameter: "p" }]] as const;

const STRING_SHAPE = { kind: "string" } as const;
const NUMBER_SHAPE = { kind: "number" } as const;
const INTEGER_SHAPE = { kind: "integer" } as const;
const BOOLEAN_SHAPE = { kind: "boolean" } as const;
const STRING_ARRAY_SHAPE = { kind: "array", items: STRING_SHAPE } as const;
const NUMBER_OBJECT_SHAPE = {
  kind: "object",
  properties: {
    R: { required: true, shape: NUMBER_SHAPE },
    G: { required: true, shape: NUMBER_SHAPE },
  },
  additional: false,
} as const;
const STRING_OBJECT_SHAPE = {
  kind: "object",
  properties: {
    k: { required: true, shape: STRING_SHAPE },
  },
  additional: false,
} as const;
const JSON_SHAPE = {
  kind: "object",
  properties: {
    name: { required: true, shape: STRING_SHAPE },
    tags: { required: true, shape: STRING_ARRAY_SHAPE },
    active: { required: false, shape: BOOLEAN_SHAPE },
  },
  additional: false,
} as const;

// The value as it arrives on the wire, after the URL parser has encoded it, which is what the handler's match captures.
function pathContext(serialized: string): ProjectionContext {
  const request = new Request(`https://api.test/v1/items/${serialized}`);
  return {
    request,
    pathParameters: { p: new URL(request.url).pathname.slice("/v1/items/".length) },
  };
}

function queryContext(serialized: string): ProjectionContext {
  return {
    request: new Request(`https://api.test/v1/items/value?${serialized}`),
  };
}

function headerContext(name: string, serialized: string): ProjectionContext {
  return {
    request: new Request("https://api.test/v1/items/value", {
      headers: { [name]: serialized },
    }),
  };
}

function cookieContext(serialized: string): ProjectionContext {
  const equals = serialized.indexOf("=");
  if (equals < 0) {
    throw new TypeError("serialized cookie parameter lacks an equals sign");
  }
  return {
    request: new Request("https://api.test/v1/items/value"),
    cookies: { [serialized.slice(0, equals)]: serialized.slice(equals + 1) },
  };
}

function searchRequest(search: string): Request {
  return new Request(`https://api.test/v1/search${search}`);
}

// A request carrying a raw `Cookie` header beside an empty parsed record, so only the header can supply a value.
function cookieHeaderContext(header: string): ProjectionContext {
  return {
    request: new Request("https://api.test/v1/preferences", { headers: { cookie: header } }),
    cookies: {},
  };
}

function projectRequired<const S extends ParameterShape>(
  context: ProjectionContext,
  location: "path" | "query" | "header" | "cookie",
  helper: ParameterHelper,
  shape: S,
  name = "p",
  queryParameterNames: readonly string[] = [name],
): ProjectedValue<S> {
  return projectParameter(context, {
    location,
    name,
    helper,
    required: true,
    shape,
    sourcePointer: SOURCE_POINTER,
    applicationPath: [name],
    queryParameterNames,
  });
}

function projectOptional<const S extends ParameterShape>(
  context: ProjectionContext,
  location: "path" | "query" | "header" | "cookie",
  helper: ParameterHelper,
  shape: S,
  name = "p",
  queryParameterNames: readonly string[] = [name],
): ProjectedValue<S> | undefined {
  return projectParameter(context, {
    location,
    name,
    helper,
    required: false,
    shape,
    sourcePointer: SOURCE_POINTER,
    applicationPath: [name],
    queryParameterNames,
  });
}

function projectContentHeader<const S extends ParameterShape>(
  value: string,
  shape: S,
): ProjectedValue<S> {
  return projectRequired(headerContext("p", value), "header", "content-json-header", shape);
}

function expectDecodeError(project: () => unknown): void {
  assert.throws(project, OastsHandlerError);
}

// Checks a decode failure that refuses a name-value pair sent more than once, naming what the pair is.
function repeated(location: string, name: string): (error: unknown) => true {
  return (error) => {
    assert.ok(error instanceof OastsHandlerError);
    assert.equal(error.code, "parameter-decode");
    assert.ok(error.cause instanceof TypeError);
    assert.equal(error.cause.message, `${location} ${name} occurs more than once`);
    return true;
  };
}

describe("MSW parameter projection round trips", () => {
  test("all path helpers invert the real serializers", () => {
    const object = { R: 100, G: 200 };
    const strings = ["blue", "black"];

    const simple = serializePathSimple("p", 42, false);
    assert.equal(projectRequired(pathContext(simple), "path", "path-simple", INTEGER_SHAPE), 42);

    const simpleExplode = serializePathSimpleExplode("p", object, false);
    assert.deepEqual(
      projectRequired(
        pathContext(simpleExplode),
        "path",
        "path-simple-explode",
        NUMBER_OBJECT_SHAPE,
      ),
      object,
    );

    const label = serializePathLabel("p", strings, false);
    assert.deepEqual(
      projectRequired(pathContext(label), "path", "path-label", STRING_ARRAY_SHAPE),
      strings,
    );

    const labelExplode = serializePathLabelExplode("p", "blue", false);
    assert.equal(
      projectRequired(pathContext(labelExplode), "path", "path-label-explode", STRING_SHAPE),
      "blue",
    );

    const matrix = serializePathMatrix("p", object, false);
    assert.deepEqual(
      projectRequired(pathContext(matrix), "path", "path-matrix", NUMBER_OBJECT_SHAPE),
      object,
    );

    const matrixExplode = serializePathMatrixExplode("p", object, false);
    assert.deepEqual(
      projectRequired(
        pathContext(matrixExplode),
        "path",
        "path-matrix-explode",
        NUMBER_OBJECT_SHAPE,
      ),
      object,
    );

    const json = { name: "blue", tags: ["a", "b"], active: true };
    const content = serializeContentJsonPath("p", json, false);
    assert.deepEqual(
      projectRequired(pathContext(content), "path", "content-json-path", JSON_SHAPE),
      json,
    );

    const dotted = ["a.b", "c"];
    const safeLabel = serializePathLabel("p", dotted, false);
    assert.equal(safeLabel, ".a.b,c");
    assert.deepEqual(
      projectRequired(pathContext(safeLabel), "path", "path-label", STRING_ARRAY_SHAPE),
      dotted,
    );

    const ambiguousLabel = serializePathLabelExplode("p", dotted, false);
    assert.equal(ambiguousLabel, ".a.b.c");
    expectDecodeError(() =>
      projectRequired(
        pathContext(ambiguousLabel),
        "path",
        "path-label-explode",
        STRING_ARRAY_SHAPE,
      ),
    );

    const ambiguousObject = serializePathLabelExplode("p", { k: "a.b" }, false);
    assert.equal(ambiguousObject, ".k=a.b");
    expectDecodeError(() =>
      projectRequired(
        pathContext(ambiguousObject),
        "path",
        "path-label-explode",
        STRING_OBJECT_SHAPE,
      ),
    );

    const emptyLabel = serializePathLabelExplode("p", [], false);
    assert.equal(emptyLabel, "");
    expectDecodeError(() =>
      projectRequired(pathContext(emptyLabel), "path", "path-label-explode", STRING_ARRAY_SHAPE),
    );

    const emptyMatrixArray = serializePathMatrixExplode("p", [], false);
    assert.equal(emptyMatrixArray, "");
    assert.deepEqual(
      projectRequired(
        pathContext(emptyMatrixArray),
        "path",
        "path-matrix-explode",
        STRING_ARRAY_SHAPE,
      ),
      [],
    );

    const emptyObjectShape = { kind: "object", properties: {}, additional: false } as const;
    const emptyMatrixObject = serializePathMatrixExplode("p", {}, false);
    assert.equal(emptyMatrixObject, "");
    assert.deepEqual(
      projectRequired(
        pathContext(emptyMatrixObject),
        "path",
        "path-matrix-explode",
        emptyObjectShape,
      ),
      {},
    );

    const wrappedCollections = [
      { kind: "nullable", value: STRING_ARRAY_SHAPE },
      { kind: "union", variants: [STRING_SHAPE, STRING_ARRAY_SHAPE] },
      {
        kind: "intersection",
        variants: [{ kind: "unknown" }, STRING_OBJECT_SHAPE],
      },
    ] as const;
    for (const shape of wrappedCollections) {
      expectDecodeError(() =>
        projectRequired(pathContext(ambiguousLabel), "path", "path-label-explode", shape),
      );
    }

    const wrappedScalars = [
      { kind: "nullable", value: STRING_SHAPE },
      { kind: "union", variants: [STRING_SHAPE] },
      { kind: "intersection", variants: [STRING_SHAPE, STRING_SHAPE] },
    ] as const;
    for (const shape of wrappedScalars) {
      assert.equal(
        projectRequired(pathContext(".blue"), "path", "path-label-explode", shape),
        "blue",
      );
    }
  });

  test("all query helpers invert the real serializers", () => {
    const object = { R: 100, G: 200 };
    const strings = ["blue", "black"];

    const form = serializeQueryForm("p", object, false);
    assert.deepEqual(
      projectRequired(queryContext(form), "query", "query-form", NUMBER_OBJECT_SHAPE),
      object,
    );

    const formExplode = serializeQueryFormExplode("p", strings, false);
    assert.deepEqual(
      projectRequired(queryContext(formExplode), "query", "query-form-explode", STRING_ARRAY_SHAPE),
      strings,
    );

    const space = serializeQuerySpaceDelimited("p", strings, false);
    assert.deepEqual(
      projectRequired(queryContext(space), "query", "query-space-delimited", STRING_ARRAY_SHAPE),
      strings,
    );

    const spaceObject = serializeQuerySpaceDelimitedObject("p", object, false);
    assert.deepEqual(
      projectRequired(
        queryContext(spaceObject),
        "query",
        "query-space-delimited-object",
        NUMBER_OBJECT_SHAPE,
      ),
      object,
    );

    const pipe = serializeQueryPipeDelimited("p", strings, false);
    assert.deepEqual(
      projectRequired(queryContext(pipe), "query", "query-pipe-delimited", STRING_ARRAY_SHAPE),
      strings,
    );

    const pipeObject = serializeQueryPipeDelimitedObject("p", object, false);
    assert.deepEqual(
      projectRequired(
        queryContext(pipeObject),
        "query",
        "query-pipe-delimited-object",
        NUMBER_OBJECT_SHAPE,
      ),
      object,
    );

    const deep = serializeQueryDeepObject("p", object, false);
    assert.deepEqual(
      projectRequired(queryContext(deep), "query", "query-deep-object", NUMBER_OBJECT_SHAPE),
      object,
    );

    const extended = serializeQueryDeepObjectExtended("p", strings, false);
    assert.deepEqual(
      projectRequired(
        queryContext(extended),
        "query",
        "query-deep-object-extended",
        STRING_ARRAY_SHAPE,
      ),
      strings,
    );

    const json = { name: "blue", tags: ["a", "b"], active: true };
    const content = serializeContentJsonQuery("p", json, false);
    assert.deepEqual(
      projectRequired(queryContext(content), "query", "content-json-query", JSON_SHAPE),
      json,
    );

    const reservedArray = ["a,b", "c"];
    const reservedArrayWire = serializeQueryForm("p", reservedArray, true);
    assert.equal(reservedArrayWire, "p=a,b,c");
    expectDecodeError(() =>
      projectParameter(queryContext(reservedArrayWire), {
        location: "query",
        name: "p",
        helper: "query-form",
        required: true,
        allowReserved: true,
        shape: STRING_ARRAY_SHAPE,
        sourcePointer: SOURCE_POINTER,
        applicationPath: ["p"],
        queryParameterNames: ["p"],
      }),
    );

    const reservedScalar = "a&b=1";
    const reservedScalarWire = serializeQueryForm("p", reservedScalar, true);
    assert.equal(reservedScalarWire, "p=a&b=1");
    expectDecodeError(() =>
      projectParameter(queryContext(reservedScalarWire), {
        location: "query",
        name: "p",
        helper: "query-form",
        required: true,
        allowReserved: true,
        shape: STRING_SHAPE,
        sourcePointer: SOURCE_POINTER,
        applicationPath: ["p"],
        queryParameterNames: ["p"],
      }),
    );
  });

  test("all header helpers invert the real serializers", () => {
    const object = { R: 100, G: 200 };
    const simple = serializeHeaderSimple("X-Value", object, false);
    assert.deepEqual(
      projectRequired(
        headerContext("X-Value", simple),
        "header",
        "header-simple",
        NUMBER_OBJECT_SHAPE,
        "X-Value",
      ),
      object,
    );

    const exploded = serializeHeaderSimpleExplode("X-Value", object, false);
    assert.deepEqual(
      projectRequired(
        headerContext("X-Value", exploded),
        "header",
        "header-simple-explode",
        NUMBER_OBJECT_SHAPE,
        "X-Value",
      ),
      object,
    );

    for (const value of ["%41", "a%2Cb", "50%"] as const) {
      const wire = serializeHeaderSimple("X-Value", value, false);
      assert.equal(wire, value);
      assert.equal(
        projectRequired(
          headerContext("X-Value", wire),
          "header",
          "header-simple",
          STRING_SHAPE,
          "X-Value",
        ),
        value,
      );
    }

    const delimited = { k: "a,b" };
    const delimitedWire = serializeHeaderSimpleExplode("X-Value", delimited, false);
    assert.equal(delimitedWire, "k=a,b");
    assert.deepEqual(
      projectRequired(
        headerContext("X-Value", delimitedWire),
        "header",
        "header-simple-explode",
        STRING_OBJECT_SHAPE,
        "X-Value",
      ),
      delimited,
    );

    const array = ["%41", "50%"];
    const arrayWire = serializeHeaderSimple("X-Value", array, false);
    assert.equal(arrayWire, "%41,50%");
    assert.deepEqual(
      projectRequired(
        headerContext("X-Value", arrayWire),
        "header",
        "header-simple",
        STRING_ARRAY_SHAPE,
        "X-Value",
      ),
      array,
    );

    const emptyObject = { kind: "object", properties: {}, additional: false } as const;
    assert.deepEqual(
      projectRequired(
        headerContext("X-Value", ""),
        "header",
        "header-simple-explode",
        emptyObject,
        "X-Value",
      ),
      {},
    );

    const openObject = {
      kind: "object",
      properties: {},
      additional: STRING_SHAPE,
    } as const;
    assert.deepEqual(
      projectRequired(
        headerContext("X-Value", "first=a,second=b"),
        "header",
        "header-simple-explode",
        openObject,
        "X-Value",
      ),
      { first: "a", second: "b" },
    );

    const json = { name: "blue", tags: ["a", "b"] };
    const content = serializeContentJsonHeader("X-Value", json, false);
    assert.deepEqual(
      projectRequired(
        headerContext("X-Value", content),
        "header",
        "content-json-header",
        JSON_SHAPE,
        "X-Value",
      ),
      json,
    );
  });

  test("cookie helpers invert the client serializers", () => {
    const object = { k: "a,b" };
    const wire = serializeQueryForm("p", object, false);
    assert.equal(wire, "p=k,a%2Cb");
    assert.deepEqual(
      projectRequired(cookieContext(wire), "cookie", "query-form", STRING_OBJECT_SHAPE),
      object,
    );

    const json = { name: "blue", tags: ["a", "b"] };
    const jsonWire = serializeContentJsonQuery("p", json, false);
    assert.deepEqual(
      projectRequired(cookieContext(jsonWire), "cookie", "content-json-query", JSON_SHAPE),
      json,
    );
  });

  // Reserved expansion sends a pre-encoded triple unchanged, so the handler decodes it to the character it encodes, exactly as it decodes a reserved character the serializer itself encoded.
  test("a scalar reserved path or cookie value decodes its pre-encoded triples", () => {
    const pathWire = serializePathSimple("p", "a%2Fb,c", true);
    assert.equal(pathWire, "a%2Fb,c");
    assert.equal(
      projectRequired(pathContext(pathWire), "path", "path-simple", STRING_SHAPE),
      "a/b,c",
    );

    const cookieWire = serializeCookieForm("p", "a%2Cb/c", true);
    assert.equal(cookieWire, "p=a%2Cb/c");
    assert.equal(
      projectRequired(cookieContext(cookieWire), "cookie", "query-form", STRING_SHAPE),
      "a,b/c",
    );
  });
});

describe("MSW malformed parameter projection", () => {
  test("an optional absent value stays absent", () => {
    assert.equal(
      projectOptional(queryContext("other=value"), "query", "query-form", STRING_SHAPE),
      undefined,
    );
    assert.equal(
      projectOptional(pathContext("value"), "cookie", "query-form", STRING_SHAPE),
      undefined,
    );
    assert.equal(
      projectOptional(
        { ...pathContext("value"), cookies: {} },
        "cookie",
        "query-form",
        STRING_SHAPE,
      ),
      undefined,
    );
    assert.equal(
      projectOptional(pathContext("value"), "cookie", "content-json-query", STRING_SHAPE),
      undefined,
    );
  });

  test("a malformed required value rejects before the resolver can run", () => {
    assert.throws(
      () => projectRequired(pathContext("not-an-integer"), "path", "path-simple", INTEGER_SHAPE),
      (error: unknown) => {
        assert.ok(error instanceof OastsHandlerError);
        assert.equal(error.code, "parameter-decode");
        assert.deepEqual(error.sourcePointer, SOURCE_POINTER);
        assert.deepEqual(error.applicationPath, ["p"]);
        assert.ok(error.cause instanceof TypeError);
        return true;
      },
    );
  });

  test("missing values and path mismatches are decode errors only when required", () => {
    const noQuery: ProjectionContext = {
      request: new Request("https://api.test/v1/items/value"),
    };
    assert.equal(projectOptional(noQuery, "query", "query-form", STRING_SHAPE), undefined);
    assert.equal(projectOptional(noQuery, "query", "content-json-query", STRING_SHAPE), undefined);
    assert.equal(projectOptional(noQuery, "header", "header-simple", STRING_SHAPE), undefined);
    assert.equal(
      projectOptional(noQuery, "header", "content-json-header", STRING_SHAPE),
      undefined,
    );
    assert.equal(
      projectOptional(pathContext("value"), "path", "path-simple", STRING_SHAPE, "absent"),
      undefined,
    );
    assert.equal(
      projectOptional(pathContext("value"), "path", "content-json-path", STRING_SHAPE, "absent"),
      undefined,
    );

    expectDecodeError(() => projectRequired(noQuery, "query", "query-form", STRING_SHAPE));
    const wrongPath: ProjectionContext = {
      request: new Request("https://api.test/v1/other/value"),
      pathParameters: {},
    };
    expectDecodeError(() => projectRequired(wrongPath, "path", "path-simple", STRING_SHAPE));

    const root: ProjectionContext = {
      request: new Request("https://api.test/"),
      pathParameters: {},
    };
    assert.equal(projectOptional(root, "path", "path-simple", STRING_SHAPE), undefined);
  });

  test("invalid helper/location pairings and query framing are rejected", () => {
    expectDecodeError(() =>
      projectRequired(pathContext("x"), "path", "header-simple", STRING_SHAPE),
    );
    expectDecodeError(() =>
      projectRequired(headerContext("p", "x"), "header", "path-simple", STRING_SHAPE),
    );
    expectDecodeError(() =>
      projectRequired(queryContext("p=x"), "query", "path-simple", STRING_SHAPE),
    );
    expectDecodeError(() =>
      projectRequired(queryContext("p=a&p=b"), "query", "query-form", STRING_SHAPE),
    );
    assert.equal(projectRequired(queryContext("p"), "query", "query-form", STRING_SHAPE), "");
    expectDecodeError(() =>
      projectRequired(queryContext("p=%ZZ"), "query", "query-form", STRING_SHAPE),
    );
    expectDecodeError(() =>
      projectRequired(cookieContext("p=x"), "cookie", "query-form-explode", STRING_SHAPE),
    );
  });

  test("form explode projects primitive and object shapes without stealing sibling parameters", () => {
    assert.equal(
      projectRequired(queryContext("p=true"), "query", "query-form-explode", BOOLEAN_SHAPE),
      true,
    );
    assert.equal(
      projectRequired(queryContext("p=null"), "query", "query-form-explode", {
        kind: "nullable",
        value: INTEGER_SHAPE,
      } as const),
      null,
    );
    assert.equal(
      projectOptional(
        queryContext("other=value"),
        "query",
        "query-form-explode",
        STRING_ARRAY_SHAPE,
      ),
      undefined,
    );
    assert.equal(
      projectOptional(queryContext("other=value"), "query", "query-form-explode", STRING_SHAPE),
      undefined,
    );
    assert.deepEqual(
      projectRequired(
        queryContext("R=100&G=200&other=leave"),
        "query",
        "query-form-explode",
        NUMBER_OBJECT_SHAPE,
        "p",
        ["p", "other"],
      ),
      { R: 100, G: 200 },
    );
    assert.equal(
      projectOptional(
        queryContext("other=leave"),
        "query",
        "query-form-explode",
        NUMBER_OBJECT_SHAPE,
      ),
      undefined,
    );
    const openObject = { kind: "object", properties: {}, additional: true } as const;
    assert.equal(
      projectOptional(queryContext("other=leave"), "query", "query-form-explode", openObject, "p", [
        "p",
        "other",
      ]),
      undefined,
    );
    assert.deepEqual(
      projectRequired(queryContext("extra=value"), "query", "query-form-explode", openObject),
      { extra: "value" },
    );
  });

  test("delimited and deep-object malformed forms fail closed", () => {
    expectDecodeError(() =>
      projectRequired(queryContext("p=x"), "query", "query-space-delimited", STRING_SHAPE),
    );
    assert.equal(
      projectOptional(queryContext("other=x"), "query", "query-pipe-delimited", STRING_ARRAY_SHAPE),
      undefined,
    );
    assert.deepEqual(
      projectRequired(queryContext("p="), "query", "query-space-delimited", STRING_ARRAY_SHAPE),
      [],
    );
    expectDecodeError(() =>
      projectRequired(queryContext("p=null"), "query", "query-pipe-delimited", {
        kind: "nullable",
        value: STRING_ARRAY_SHAPE,
      } as const),
    );
    assert.equal(
      projectOptional(
        queryContext("other=x"),
        "query",
        "query-deep-object-extended",
        STRING_ARRAY_SHAPE,
      ),
      undefined,
    );
    assert.equal(
      projectOptional(queryContext("other=x"), "query", "query-deep-object", NUMBER_OBJECT_SHAPE),
      undefined,
    );
    expectDecodeError(() =>
      projectRequired(
        queryContext("p[1]=x"),
        "query",
        "query-deep-object-extended",
        STRING_ARRAY_SHAPE,
      ),
    );
    for (const malformed of ["p[-1]=x", "p[01]=x", "p[x]=x"]) {
      expectDecodeError(() =>
        projectRequired(
          queryContext(malformed),
          "query",
          "query-deep-object-extended",
          STRING_ARRAY_SHAPE,
        ),
      );
    }
    assert.equal(
      projectRequired(queryContext("p=true"), "query", "query-deep-object-extended", BOOLEAN_SHAPE),
      true,
    );
    assert.equal(
      projectRequired(queryContext("p=null"), "query", "query-deep-object-extended", {
        kind: "nullable",
        value: INTEGER_SHAPE,
      } as const),
      null,
    );
    assert.equal(
      projectOptional(
        queryContext("other=x"),
        "query",
        "query-deep-object-extended",
        BOOLEAN_SHAPE,
      ),
      undefined,
    );
    expectDecodeError(() =>
      projectRequired(queryContext("p=x"), "query", "query-deep-object", STRING_SHAPE),
    );
  });

  test("matrix framing covers primitive and array forms and rejects malformed entries", () => {
    assert.equal(
      projectRequired(pathContext(";p=true"), "path", "path-matrix-explode", BOOLEAN_SHAPE),
      true,
    );
    assert.equal(
      projectRequired(pathContext(";p=null"), "path", "path-matrix-explode", {
        kind: "nullable",
        value: INTEGER_SHAPE,
      } as const),
      null,
    );
    assert.deepEqual(
      projectRequired(pathContext(";p=a;p=b"), "path", "path-matrix-explode", STRING_ARRAY_SHAPE),
      ["a", "b"],
    );
    for (const raw of [";other=a", "p=a", ";p"]) {
      expectDecodeError(() =>
        projectRequired(pathContext(raw), "path", "path-matrix-explode", STRING_ARRAY_SHAPE),
      );
    }
    expectDecodeError(() =>
      projectRequired(pathContext(";other=true"), "path", "path-matrix-explode", BOOLEAN_SHAPE),
    );
    expectDecodeError(() =>
      projectRequired(pathContext(""), "path", "path-matrix-explode", BOOLEAN_SHAPE),
    );

    const encodedName = "p!";
    const context: ProjectionContext = {
      request: new Request("https://api.test/v1/items/;p%21=x"),
      pathParameters: { [encodedName]: ";p%21=x" },
    };
    assert.equal(projectRequired(context, "path", "path-matrix", STRING_SHAPE, encodedName), "x");
  });

  test("simple framing validates separators, declared properties, and empty collections", () => {
    assert.deepEqual(
      projectRequired(pathContext(""), "path", "path-simple", STRING_ARRAY_SHAPE),
      [],
    );
    const emptyObject = {
      kind: "object",
      properties: {},
      additional: false,
    } as const;
    assert.deepEqual(
      projectRequired(headerContext("p", ""), "header", "header-simple", emptyObject),
      {},
    );
    expectDecodeError(() =>
      projectRequired(headerContext("p", "R"), "header", "header-simple", NUMBER_OBJECT_SHAPE),
    );
    expectDecodeError(() =>
      projectRequired(
        headerContext("p", "R,100,R,200"),
        "header",
        "header-simple",
        NUMBER_OBJECT_SHAPE,
      ),
    );
    expectDecodeError(() =>
      projectRequired(
        headerContext("p", "R=100,bad"),
        "header",
        "header-simple-explode",
        NUMBER_OBJECT_SHAPE,
      ),
    );
    expectDecodeError(() =>
      projectRequired(
        headerContext("p", "R=100,X=bad"),
        "header",
        "header-simple-explode",
        NUMBER_OBJECT_SHAPE,
      ),
    );
    expectDecodeError(() =>
      projectRequired(
        headerContext("p", "bad"),
        "header",
        "header-simple-explode",
        STRING_OBJECT_SHAPE,
      ),
    );
    expectDecodeError(() =>
      projectRequired(pathContext("R=100,bad"), "path", "path-simple-explode", NUMBER_OBJECT_SHAPE),
    );
    expectDecodeError(() =>
      projectRequired(
        headerContext("p", "X,100,G,200"),
        "header",
        "header-simple",
        NUMBER_OBJECT_SHAPE,
      ),
    );
    expectDecodeError(() =>
      projectRequired(headerContext("p", "R,100"), "header", "header-simple", NUMBER_OBJECT_SHAPE),
    );
    expectDecodeError(() =>
      projectRequired(pathContext("blue"), "path", "path-label", STRING_SHAPE),
    );
  });

  test("open and schema-valued object properties are decoded safely", () => {
    const open = {
      kind: "object",
      properties: {},
      additional: true,
    } as const;
    assert.deepEqual(
      projectRequired(headerContext("p", "extra,value"), "header", "header-simple", open),
      { extra: "value" },
    );
    const numeric = {
      kind: "object",
      properties: {},
      additional: NUMBER_SHAPE,
    } as const;
    assert.deepEqual(
      projectRequired(headerContext("p", "extra,1"), "header", "header-simple", numeric),
      { extra: 1 },
    );
    const proto = projectRequired(
      headerContext("p", "__proto__,safe"),
      "header",
      "header-simple",
      open,
    );
    assert.deepEqual(Object.keys(proto), ["__proto__"]);

    const declaredProto = {
      kind: "object",
      properties: {
        ["__proto__"]: { required: true, shape: STRING_SHAPE },
      },
      additional: false,
    } as const;
    assert.deepEqual(
      projectRequired(
        headerContext("p", "__proto__,safe"),
        "header",
        "header-simple",
        declaredProto,
      ),
      { ["__proto__"]: "safe" },
    );
  });

  test("scalar coercion follows nullable, literal, union, and intersection declarations", () => {
    const nullable = { kind: "nullable", value: INTEGER_SHAPE } as const;
    assert.equal(projectRequired(pathContext("null"), "path", "path-simple", nullable), null);
    assert.equal(projectRequired(pathContext("2"), "path", "path-simple", nullable), 2);

    const literal = {
      kind: "literal",
      values: [{ ignored: true }, "blue", 2, true, null],
    } as const;
    assert.equal(projectRequired(pathContext("blue"), "path", "path-simple", literal), "blue");
    expectDecodeError(() =>
      projectRequired(pathContext("missing"), "path", "path-simple", literal),
    );

    const union = {
      kind: "union",
      variants: [INTEGER_SHAPE, BOOLEAN_SHAPE],
    } as const;
    assert.equal(projectRequired(pathContext("true"), "path", "path-simple", union), true);
    const sameUnion = {
      kind: "union",
      variants: [STRING_SHAPE, { kind: "literal", values: ["x"] }],
    } as const;
    assert.equal(projectRequired(pathContext("x"), "path", "path-simple", sameUnion), "x");
    const distinctUnion = {
      kind: "union",
      variants: [STRING_SHAPE, INTEGER_SHAPE],
    } as const;
    expectDecodeError(() =>
      projectRequired(pathContext("1"), "path", "path-simple", distinctUnion),
    );
    const arrayUnion = {
      kind: "union",
      variants: [STRING_ARRAY_SHAPE, { kind: "array", items: { kind: "literal", values: ["x"] } }],
    } as const;
    assert.deepEqual(
      projectRequired(queryContext("p=x&p=x"), "query", "query-form-explode", arrayUnion),
      ["x", "x"],
    );
    const objectUnion = {
      kind: "union",
      variants: [
        {
          kind: "object",
          properties: { R: { required: true, shape: NUMBER_SHAPE } },
          additional: false,
        },
        {
          kind: "object",
          properties: { G: { required: true, shape: NUMBER_SHAPE } },
          additional: false,
        },
      ],
    } as const;
    const green = { G: 200 };
    assert.deepEqual(
      projectRequired(
        queryContext(serializeQueryForm("p", green, false)),
        "query",
        "query-form",
        objectUnion,
      ),
      green,
    );

    const intersection = {
      kind: "intersection",
      variants: [STRING_SHAPE, { kind: "literal", values: ["x"] }],
    } as const;
    assert.equal(projectRequired(pathContext("x"), "path", "path-simple", intersection), "x");
    expectDecodeError(() =>
      projectRequired(pathContext("1"), "path", "path-simple", {
        kind: "intersection",
        variants: [STRING_SHAPE, INTEGER_SHAPE],
      } as const),
    );
    expectDecodeError(() =>
      projectRequired(pathContext("x"), "path", "path-simple", {
        kind: "intersection",
        variants: [],
      } as const),
    );

    const composedProperties = {
      kind: "object",
      properties: {
        nullable: { required: true, shape: nullable },
        union: { required: true, shape: union },
        intersection: { required: true, shape: intersection },
      },
      additional: false,
    } as const;
    assert.deepEqual(
      projectRequired(
        headerContext("p", "nullable,null,union,true,intersection,x"),
        "header",
        "header-simple",
        composedProperties,
      ),
      { nullable: null, union: true, intersection: "x" },
    );
    assert.deepEqual(
      projectRequired(
        headerContext("p", "nullable,2,union,true,intersection,x"),
        "header",
        "header-simple",
        composedProperties,
      ),
      { nullable: 2, union: true, intersection: "x" },
    );
  });

  test("scalar enums preserve their inferred members and reject undeclared values", () => {
    const sorting = { kind: "string", enum: ["asc", "desc"] } as const;
    const sort: "asc" | "desc" = projectRequired(
      queryContext("p=asc"),
      "query",
      "query-form",
      sorting,
    );
    assert.equal(sort, "asc");

    const authors = {
      kind: "array",
      items: { kind: "string", enum: ["user", "bot"] },
    } as const;
    const authorTypes: ("user" | "bot")[] = projectRequired(
      queryContext("p=user&p=bot"),
      "query",
      "query-form-explode",
      authors,
    );
    assert.deepEqual(authorTypes, ["user", "bot"]);

    assert.equal(
      projectRequired(pathContext("2"), "path", "path-simple", {
        kind: "integer",
        enum: [1, 2],
      } as const),
      2,
    );
    assert.equal(
      projectRequired(pathContext("null"), "path", "path-simple", {
        kind: "null",
        enum: [null],
      } as const),
      null,
    );

    assert.throws(
      () => projectRequired(queryContext("p=sideways"), "query", "query-form", sorting),
      (error: unknown) => {
        assert.ok(error instanceof OastsHandlerError);
        assert.equal(error.code, "parameter-decode");
        assert.ok(error.cause instanceof TypeError);
        return true;
      },
    );
    expectDecodeError(() =>
      projectRequired(queryContext("p=user&p=system"), "query", "query-form-explode", authors),
    );
    expectDecodeError(() =>
      projectRequired(pathContext("3"), "path", "path-simple", {
        kind: "integer",
        enum: [1, 2],
      } as const),
    );
  });

  test("primitive scalar coercion accepts only canonical values", () => {
    assert.equal(
      projectRequired(pathContext("false"), "path", "path-simple", BOOLEAN_SHAPE),
      false,
    );
    expectDecodeError(() =>
      projectRequired(pathContext("yes"), "path", "path-simple", BOOLEAN_SHAPE),
    );
    for (const value of ["yes", "1.0", "Infinity", "NaN"]) {
      expectDecodeError(() =>
        projectRequired(pathContext(value), "path", "path-simple", NUMBER_SHAPE),
      );
    }
    expectDecodeError(() =>
      projectRequired(pathContext("1.5"), "path", "path-simple", INTEGER_SHAPE),
    );
    assert.equal(
      projectRequired(pathContext("null"), "path", "path-simple", { kind: "null" } as const),
      null,
    );
    expectDecodeError(() =>
      projectRequired(pathContext("x"), "path", "path-simple", { kind: "null" } as const),
    );
    expectDecodeError(() =>
      projectRequired(pathContext("x"), "path", "path-simple", { kind: "never" } as const),
    );
    expectDecodeError(() =>
      projectRequired(pathContext("x"), "path", "path-simple", {
        kind: "array",
        items: { kind: "object", properties: {}, additional: false },
      } as const),
    );
  });

  test("content JSON validates every supported schema shape", () => {
    assert.equal(
      projectContentHeader("null", { kind: "nullable", value: STRING_SHAPE } as const),
      null,
    );
    assert.equal(
      projectContentHeader('"x"', { kind: "nullable", value: STRING_SHAPE } as const),
      "x",
    );
    assert.equal(projectContentHeader("null", { kind: "null" } as const), null);
    assert.equal(projectContentHeader("true", BOOLEAN_SHAPE), true);
    assert.equal(projectContentHeader("1.5", NUMBER_SHAPE), 1.5);
    assert.deepEqual(
      projectContentHeader("[1,2]", { kind: "array", items: INTEGER_SHAPE } as const),
      [1, 2],
    );
    assert.deepEqual(projectContentHeader('{"x":1}', { kind: "unknown" } as const), { x: 1 });

    const union = { kind: "union", variants: [INTEGER_SHAPE, STRING_SHAPE] } as const;
    assert.equal(projectContentHeader('"x"', union), "x");
    const intersection = {
      kind: "intersection",
      variants: [{ kind: "unknown" }, NUMBER_SHAPE],
    } as const;
    assert.equal(projectContentHeader("2", intersection), 2);
    assert.deepEqual(
      projectContentHeader('[1,{"x":2}]', {
        kind: "literal",
        values: [[1, { x: 2 }], [1], { x: 2 }],
      } as const),
      [1, { x: 2 }],
    );
    assert.equal(
      projectContentHeader('"asc"', { kind: "string", enum: ["asc", "desc"] } as const),
      "asc",
    );
    expectDecodeError(() =>
      projectContentHeader('"sideways"', { kind: "string", enum: ["asc", "desc"] } as const),
    );

    for (const [value, shape] of [
      ["true", { kind: "string" }],
      ['"x"', { kind: "boolean" }],
      ['"x"', { kind: "null" }],
      ['"x"', { kind: "number" }],
      ["1.5", { kind: "integer" }],
      ["{}", { kind: "array", items: STRING_SHAPE }],
      ["[]", JSON_SHAPE],
      ["null", { kind: "never" }],
      ["true", { kind: "literal", values: [false] }],
      ["true", { kind: "union", variants: [STRING_SHAPE, NUMBER_SHAPE] }],
      ["1", { kind: "intersection", variants: [] }],
    ] as const) {
      expectDecodeError(() => projectContentHeader(value, shape));
    }
  });

  test("content JSON objects enforce required and additional-property shapes", () => {
    expectDecodeError(() => projectContentHeader('{"tags":[]}', JSON_SHAPE));
    expectDecodeError(() => projectContentHeader('{"name":"x","tags":[],"extra":1}', JSON_SHAPE));

    const optional = {
      kind: "object",
      properties: { value: { required: false, shape: STRING_SHAPE } },
      additional: true,
    } as const;
    assert.deepEqual(projectContentHeader('{"extra":{"nested":true}}', optional), {
      extra: { nested: true },
    });
    const numericAdditional = {
      kind: "object",
      properties: { fixed: { required: true, shape: STRING_SHAPE } },
      additional: NUMBER_SHAPE,
    } as const;
    assert.deepEqual(projectContentHeader('{"fixed":"x","extra":2}', numericAdditional), {
      fixed: "x",
      extra: 2,
    });
    expectDecodeError(() => projectContentHeader('{"fixed":"x","extra":"bad"}', numericAdditional));
  });

  // Projection is serialization run backwards, so every lookup here can legitimately come back
  // empty. These pin what each of those states does, because the narrowings that make the file
  // compile under noUncheckedIndexedAccess all sit on exactly these lookups — and a narrowing that
  // quietly changed one of them would otherwise show up only in a consumer's mock.
  test("empty lookups keep their outcomes when the index misses", () => {
    // A cookie name that names an Object.prototype member is absent, not inherited. Reading the
    // record without an own-property check would hand the resolver a function.
    for (const inherited of ["toString", "constructor", "__proto__"]) {
      assert.equal(
        projectOptional(
          { ...pathContext("value"), cookies: {} },
          "cookie",
          "query-form",
          STRING_SHAPE,
          inherited,
        ),
        undefined,
      );
    }

    // A single-occurrence query lookup: absent is absent, one resolves, and a repeat is an error
    // rather than a silent first-wins.
    assert.equal(
      projectOptional(queryContext("other=1"), "query", "query-form", STRING_SHAPE),
      undefined,
    );
    assert.equal(
      projectRequired(queryContext("p=one"), "query", "query-form", STRING_SHAPE),
      "one",
    );
    expectDecodeError(() =>
      projectRequired(queryContext("p=one&p=two"), "query", "query-form", STRING_SHAPE),
    );

    // A non-exploded object decodes name/value alternately, so an odd component count has no
    // final value to pair and must fail rather than pair a name with undefined.
    expectDecodeError(() =>
      projectRequired(queryContext("p=k,a,orphan"), "query", "query-form", STRING_OBJECT_SHAPE),
    );

    // Exploded matrix framing: a primitive needs exactly one entry, under its own name.
    assert.equal(
      projectRequired(pathContext(";p=x"), "path", "path-matrix-explode", STRING_SHAPE),
      "x",
    );
    expectDecodeError(() =>
      projectRequired(pathContext(";other=x"), "path", "path-matrix-explode", STRING_SHAPE),
    );
    expectDecodeError(() =>
      projectRequired(pathContext(";p=x;p=y"), "path", "path-matrix-explode", STRING_SHAPE),
    );

    // A union whose branches disagree has no single decoding; one that no branch accepts has none.
    const union = { kind: "union", variants: [STRING_SHAPE, NUMBER_SHAPE] } as const;
    assert.equal(projectRequired(pathContext("plain"), "path", "path-simple", union), "plain");
    expectDecodeError(() =>
      projectRequired(pathContext("x"), "path", "path-simple", {
        kind: "union",
        variants: [NUMBER_SHAPE, BOOLEAN_SHAPE],
      }),
    );
  });
});

describe("MSW path template matching", () => {
  const BASE = "https://api.test/v1";
  const ITEM_PATTERN = "/items/*";
  const PROJECTED_P = {
    location: "path",
    name: "p",
    helper: "path-simple",
    required: true,
    shape: STRING_SHAPE,
    sourcePointer: SOURCE_POINTER,
    applicationPath: ["p"],
    queryParameterNames: [],
  } as const;

  // The handler projects `p` from the match MSW hands its resolver, as a generated handler does, so a request that matches but cannot be projected rejects here rather than reading as a miss.
  const projected = async (
    url: string,
    pathPattern: string,
    pathTemplate: PathTemplate,
    options: { readonly baseUrl?: string; readonly resolutionBase?: string } = {},
  ): Promise<string | null> => {
    const handler = pathTemplateHandler<Record<string, string>, never, string>(
      "GET",
      options.baseUrl ?? BASE,
      pathPattern,
      pathTemplate,
      ({ request, params }) => {
        const value = projectParameter({ request, pathParameters: params }, PROJECTED_P);
        return HttpResponse.text(typeof value === "string" ? value : "not a string");
      },
    );
    const response = await getResponse(
      [handler],
      new Request(url),
      options.resolutionBase === undefined ? undefined : { baseUrl: options.resolutionBase },
    );
    return response === undefined ? null : response.text();
  };

  // The wildcard pattern also admits these near misses; the template must not.
  test("only the exact template matches, with or without a trailing slash", async () => {
    assert.equal(await projected(`${BASE}/items/7`, ITEM_PATTERN, PATH_TEMPLATE), "7");
    assert.equal(await projected(`${BASE}/items/7/`, ITEM_PATTERN, PATH_TEMPLATE), "7");
    assert.equal(await projected(`${BASE}/items/`, ITEM_PATTERN, PATH_TEMPLATE), "");
    assert.equal(await projected(`${BASE}/items`, ITEM_PATTERN, PATH_TEMPLATE), null);
    assert.equal(await projected(`${BASE}/items/7/more`, ITEM_PATTERN, PATH_TEMPLATE), null);
    assert.equal(await projected(`${BASE}/other/7`, ITEM_PATTERN, PATH_TEMPLATE), null);
    assert.equal(await projected("https://api.test/v2/items/7", ITEM_PATTERN, PATH_TEMPLATE), null);
  });

  // The template compares paths only, so these rest on MSW's own pattern and method still taking part.
  test("MSW's pattern still decides the origin and the method", async () => {
    assert.equal(
      await projected("https://other.test/v1/items/7", ITEM_PATTERN, PATH_TEMPLATE),
      null,
    );
    const handler = pathTemplateHandler("GET", BASE, ITEM_PATTERN, PATH_TEMPLATE, () =>
      HttpResponse.text("matched"),
    );
    assert.equal(
      await getResponse([handler], new Request(`${BASE}/items/7`, { method: "DELETE" })),
      undefined,
    );
  });

  // MSW resolves the whole pattern, so `v1` lands under the resolution base's directory and `""` puts the template at the root.
  test("a relative base URL resolves against the resolution base MSW supplies", async () => {
    const resolutionBase = "http://localhost:9090/app/";
    for (const baseUrl of ["v1", "/app/v1"]) {
      const relative = { baseUrl, resolutionBase };
      assert.equal(
        await projected(`${resolutionBase}v1/items/7`, ITEM_PATTERN, PATH_TEMPLATE, relative),
        "7",
      );
      assert.equal(
        await projected(`${resolutionBase}v1/items/7/more`, ITEM_PATTERN, PATH_TEMPLATE, relative),
        null,
      );
    }
    assert.equal(
      await projected("http://localhost:9090/items/7", ITEM_PATTERN, PATH_TEMPLATE, {
        baseUrl: "",
        resolutionBase,
      }),
      "7",
    );
  });

  // Without a resolution base MSW falls back to the document location, and without either a relative pattern matches nothing.
  test("a relative base URL resolves against the document location when MSW supplies no base", async () => {
    const relative = { baseUrl: "v1" };
    const url = "http://localhost:9090/app/v1/items/7";
    assert.equal(await projected(url, ITEM_PATTERN, PATH_TEMPLATE, relative), null);
    assert.equal(Reflect.get(globalThis, "location"), undefined);
    Object.defineProperty(globalThis, "location", {
      configurable: true,
      value: { href: "http://localhost:9090/app/index.html" },
    });
    try {
      assert.equal(await projected(url, ITEM_PATTERN, PATH_TEMPLATE, relative), "7");
      assert.equal(await projected(`${url}/more`, ITEM_PATTERN, PATH_TEMPLATE, relative), null);
      // A resolution base still wins over the location.
      assert.equal(
        await projected("http://localhost:9090/v1/items/7", ITEM_PATTERN, PATH_TEMPLATE, {
          ...relative,
          resolutionBase: "http://localhost:9090/",
        }),
        "7",
      );
    } finally {
      Reflect.deleteProperty(globalThis, "location");
    }
  });

  // A handler outlives one request, and MSW may hand each request a different resolution base.
  test("one handler matches each request against the base that request resolves", async () => {
    const handler = pathTemplateHandler<Record<string, string>, never, string>(
      "GET",
      "v1",
      ITEM_PATTERN,
      PATH_TEMPLATE,
      ({ request, params }) => {
        const value = projectParameter({ request, pathParameters: params }, PROJECTED_P);
        return HttpResponse.text(typeof value === "string" ? value : "not a string");
      },
    );
    const respond = async (url: string, baseUrl: string): Promise<string | null> => {
      const response = await getResponse([handler], new Request(url), { baseUrl });
      return response === undefined ? null : response.text();
    };
    const app = "http://localhost:9090/app/";
    const other = "http://localhost:9090/other/";
    assert.equal(await respond(`${app}v1/items/7`, app), "7");
    assert.equal(await respond(`${app}v1/items/8`, app), "8");
    assert.equal(await respond(`${app}v1/items/8/more`, app), null);
    assert.equal(await respond(`${other}v1/items/9`, other), "9");
    assert.equal(await respond(`${app}v1/items/7`, app), "7");
  });

  test("a literal matches the percent-encoded form the URL parser sends", async () => {
    const template = [[{ literal: "a b\\é" }, { parameter: "p" }]] as const;
    // The URL constructor encodes the space and the é; a raw `\` would become a separator.
    // A pattern admitting every path leaves the decision to the template alone.
    const pattern = "/*";
    assert.equal(await projected(`${BASE}/a b%5Cé7`, pattern, template), "7");
    assert.equal(await projected(`${BASE}/a%20b%5c%c3%a97`, pattern, template), "7");
    assert.equal(await projected(`${BASE}/a+b%5Cé7`, pattern, template), null);
    assert.equal(await projected(`${BASE}/a b%5CE7`, pattern, template), null);
  });

  test("a parameter the template does not capture is absent from the projection", () => {
    assert.throws(
      () =>
        projectParameter(
          { request: new Request(`${BASE}/items/7`), pathParameters: { other: "7" } },
          PROJECTED_P,
        ),
      OastsHandlerError,
    );
    assert.throws(
      () => projectParameter({ request: new Request(`${BASE}/items/7`) }, PROJECTED_P),
      OastsHandlerError,
    );
  });
});

async function responseText(handler: HttpHandler, request: Request): Promise<string | null> {
  const response = await getResponse([handler], request);
  return response === undefined ? null : response.text();
}

describe("MSW handlers for methods without an http factory", () => {
  const BASE = "https://api.test/v1";
  const echo = methodHandler<never, never, string>("QUERY", `${BASE}/search`, async ({ request }) =>
    HttpResponse.text(`${request.method} ${await request.text()}`),
  );

  test("the handler matches its method and path and reads the request body", async () => {
    assert.equal(
      await responseText(echo, new Request(`${BASE}/search`, { method: "QUERY", body: '{"q":1}' })),
      'QUERY {"q":1}',
    );
    assert.equal(await responseText(echo, new Request(`${BASE}/search`)), null);
    assert.equal(
      await responseText(echo, new Request(`${BASE}/elsewhere`, { method: "QUERY", body: "{}" })),
      null,
    );
  });

  // Fetch sends a custom method with the spelling the caller gave it, so the match must not depend on case.
  test("a custom method matches whatever case the request spells it in", async () => {
    const purge = methodHandler("purge", `${BASE}/cache`, () => HttpResponse.text("purged"));
    assert.equal(
      await responseText(purge, new Request(`${BASE}/cache`, { method: "purge" })),
      "purged",
    );
    assert.equal(
      await responseText(purge, new Request(`${BASE}/cache`, { method: "PURGE" })),
      "purged",
    );
    assert.equal(await responseText(purge, new Request(`${BASE}/cache`, { method: "COPY" })), null);
  });
});

describe("MSW style: cookie projection", () => {
  const RGB_PROPERTIES = {
    R: { required: true, shape: INTEGER_SHAPE },
    G: { required: true, shape: INTEGER_SHAPE },
    B: { required: true, shape: INTEGER_SHAPE },
  } as const;
  const CLOSED_RGB_SHAPE = {
    kind: "object",
    properties: RGB_PROPERTIES,
    additional: false,
  } as const;
  const OPEN_RGB_SHAPE = { kind: "object", properties: RGB_PROPERTIES, additional: true } as const;
  const COOKIE_PARAMETER_NAMES = ["theme", "color", "rgb"] as const;

  function projectCookie<const S extends ParameterShape>(
    context: ProjectionContext,
    name: string,
    shape: S,
    // `null` leaves the names out of the descriptor; by default they are the other parameters, as the emitter lists them.
    cookieParameterNames: readonly string[] | null = COOKIE_PARAMETER_NAMES.filter(
      (other) => other !== name,
    ),
    credentialNames: readonly string[] | null = null,
  ): ProjectedValue<S> | undefined {
    return projectParameter(context, {
      location: "cookie",
      name,
      helper: "cookie-style",
      required: false,
      shape,
      sourcePointer: SOURCE_POINTER,
      applicationPath: [name],
      queryParameterNames: [],
      ...(cookieParameterNames === null ? {} : { cookieParameterNames }),
      ...(credentialNames === null ? {} : { credentialNames }),
    });
  }

  test("an exploded array reads every pair that repeats its name, in order", () => {
    assert.equal(
      serializeCookieStyle("color", ["blue", "black", "brown"], false),
      "color=blue; color=black; color=brown",
    );
    assert.deepEqual(
      projectCookie(
        cookieHeaderContext("color=blue; color=black; color=brown"),
        "color",
        STRING_ARRAY_SHAPE,
      ),
      ["blue", "black", "brown"],
    );
    assert.equal(
      projectCookie(cookieHeaderContext("theme=dark"), "color", STRING_ARRAY_SHAPE),
      undefined,
    );
  });

  test("an exploded object claims its declared properties and a closed one ignores other cookies", () => {
    assert.equal(
      serializeCookieStyle("rgb", { R: 100, G: 200, B: 150 }, false),
      "R=100; G=200; B=150",
    );
    assert.deepEqual(
      projectCookie(cookieHeaderContext("R=100; G=200; B=150; session=x"), "rgb", CLOSED_RGB_SHAPE),
      { R: 100, G: 200, B: 150 },
    );
    assert.equal(
      projectCookie(cookieHeaderContext("session=x"), "rgb", CLOSED_RGB_SHAPE),
      undefined,
    );
  });

  test("an object with additional properties still claims only its declared properties", () => {
    assert.equal(
      projectCookie(cookieHeaderContext("theme=dark; session=abc"), "rgb", OPEN_RGB_SHAPE),
      undefined,
    );
    assert.deepEqual(
      projectCookie(cookieHeaderContext("R=1; G=2; B=3; session=abc"), "rgb", OPEN_RGB_SHAPE),
      { R: 1, G: 2, B: 3 },
    );
    assert.deepEqual(
      projectCookie(cookieHeaderContext("orphan; R=1; G=2; B=3"), "rgb", OPEN_RGB_SHAPE, null),
      { R: 1, G: 2, B: 3 },
    );
  });

  test("an object leaves a cookie another parameter or a cookie API key owns to its owner", () => {
    const shape = {
      kind: "object",
      properties: {
        R: { required: true, shape: INTEGER_SHAPE },
        theme: { required: false, shape: STRING_SHAPE },
        sid: { required: false, shape: STRING_SHAPE },
      },
      additional: true,
    } as const;
    const context = cookieHeaderContext("R=1; theme=dark; sid=k");
    assert.deepEqual(projectCookie(context, "rgb", shape, ["theme"], ["sid"]), { R: 1 });
    assert.deepEqual(projectCookie(context, "rgb", shape, null, null), {
      R: 1,
      theme: "dark",
      sid: "k",
    });
    assert.equal(projectCookie(context, "theme", STRING_SHAPE, ["rgb"], ["sid"]), "dark");
  });

  test("a required object none of whose properties arrived is a missing parameter", () => {
    assert.throws(
      () =>
        projectParameter(cookieHeaderContext("theme=dark; session=abc"), {
          location: "cookie",
          name: "rgb",
          helper: "cookie-style",
          required: true,
          shape: OPEN_RGB_SHAPE,
          sourcePointer: SOURCE_POINTER,
          applicationPath: ["rgb"],
          queryParameterNames: [],
          cookieParameterNames: ["theme", "color"],
          credentialNames: [],
        }),
      (error: unknown) =>
        error instanceof OastsHandlerError &&
        error.cause instanceof TypeError &&
        error.cause.message === "required cookie parameter is absent",
    );
  });

  test("a primitive is the one pair with its name, kept as sent", () => {
    assert.equal(
      projectCookie(
        cookieHeaderContext("session=x; greeting=Hello%2C%20world!"),
        "greeting",
        STRING_SHAPE,
      ),
      "Hello%2C%20world!",
    );
    assert.equal(
      projectCookie(cookieHeaderContext("theme=dark"), "greeting", STRING_SHAPE),
      undefined,
    );
  });

  test("a repeated primitive is refused as a cookie, not as a query parameter", () => {
    assert.throws(
      () => projectCookie(cookieHeaderContext("theme=dark; theme=light"), "theme", STRING_SHAPE),
      repeated("cookie", "theme"),
    );
    assert.throws(
      () => projectRequired(queryContext("p=a&p=b"), "query", "query-form-explode", STRING_SHAPE),
      repeated("query parameter", "p"),
    );
  });

  test("a Cookie header splits on ';' with the whitespace around each pair trimmed and empty parts skipped", () => {
    assert.deepEqual(
      projectCookie(cookieHeaderContext("R=1;  G=2; B=3; "), "rgb", CLOSED_RGB_SHAPE),
      { R: 1, G: 2, B: 3 },
    );
    assert.equal(
      projectCookie(cookieHeaderContext("R=1;  theme=dark"), "theme", STRING_SHAPE),
      "dark",
    );
  });

  test("without a Cookie header the parsed cookie record is read instead", () => {
    const noHeader = { request: new Request("https://api.test/v1/preferences") };
    assert.equal(
      projectCookie({ ...noHeader, cookies: { theme: "dark" } }, "theme", STRING_SHAPE),
      "dark",
    );
    assert.equal(projectCookie(noHeader, "theme", STRING_SHAPE), undefined);
  });

  test("a value is raw from the Cookie header but percent-decoded from MSW's parsed record", async () => {
    const url = "https://api.test/v1/preferences";
    const recorder = http.get(url, ({ cookies }) => HttpResponse.json(cookies));
    const response = await getResponse(
      [recorder],
      new Request(url, { headers: { cookie: "theme=a%20b" } }),
    );
    const record: unknown = await response?.json();
    assert.deepEqual(record, { theme: "a b" });
    assert.equal(projectCookie(cookieHeaderContext("theme=a%20b"), "theme", STRING_SHAPE), "a%20b");
    assert.equal(
      projectCookie(
        { request: new Request(url), cookies: { theme: "a b" } },
        "theme",
        STRING_SHAPE,
      ),
      "a b",
    );
  });
});

describe("MSW querystring projection", () => {
  const QUERYSTRING_SOURCE = {
    logicalSourceId: "$single",
    jsonPointer: "/paths/~1search/get/parameters/0",
  } as const;
  const formField = <const N extends string, const S extends ParameterShape>(name: N, shape: S) =>
    ({
      name,
      required: false,
      sourcePointer: QUERYSTRING_SOURCE,
      decoder: "style",
      helper: "query-form-explode",
      shape,
    }) as const;
  const FORM_QUERYSTRING = {
    kind: "urlencoded",
    required: true,
    sourcePointer: QUERYSTRING_SOURCE,
    applicationPath: ["querystring"],
    fields: [formField("foo", STRING_SHAPE), formField("bar", BOOLEAN_SHAPE)],
    credentialNames: ["api_key"],
  } as const satisfies QuerystringDescriptor;
  const JSON_QUERYSTRING = {
    kind: "json",
    required: false,
    sourcePointer: QUERYSTRING_SOURCE,
    applicationPath: ["querystring"],
    shape: {
      kind: "object",
      properties: {
        numbers: { required: false, shape: { kind: "array", items: INTEGER_SHAPE } },
        flag: { required: false, shape: { kind: "nullable", value: BOOLEAN_SHAPE } },
      },
      additional: false,
    },
  } as const satisfies QuerystringDescriptor;
  const TEXT_QUERYSTRING = {
    kind: "text",
    required: true,
    sourcePointer: QUERYSTRING_SOURCE,
    applicationPath: ["querystring"],
    shape: STRING_SHAPE,
  } as const satisfies QuerystringDescriptor;

  function expectQuerystringError(project: () => unknown): void {
    assert.throws(project, (error: unknown) => {
      assert.ok(error instanceof OastsHandlerError);
      assert.equal(error.code, "parameter-decode");
      assert.deepEqual(error.sourcePointer, QUERYSTRING_SOURCE);
      assert.deepEqual(error.applicationPath, ["querystring"]);
      assert.ok(error.cause instanceof Error);
      return true;
    });
  }

  test("a form decodes the client's bytes and the raw plus a URLSearchParams sender writes alike", () => {
    assert.equal(
      encodeFormUrlencodedBody([
        { name: "foo", value: "a + b" },
        { name: "bar", value: true },
      ]),
      "foo=a%20%2B%20b&bar=true",
    );
    for (const search of ["?foo=a%20%2B%20b&bar=true", "?foo=a+%2B+b&bar=true"]) {
      const projected = projectQuerystring(searchRequest(search), FORM_QUERYSTRING);
      // Typed reads: each field projects to its own shape's type, not to `unknown`.
      const foo: string | undefined = projected.foo;
      const bar: boolean | undefined = projected.bar;
      assert.deepEqual([foo, bar], ["a + b", true]);
      assert.deepEqual(projected, { foo: "a + b", bar: true });
    }
  });

  test("a form leaves out the query API keys the client appends after it", () => {
    assert.deepEqual(projectQuerystring(searchRequest("?foo=x&api_key=secret"), FORM_QUERYSTRING), {
      foo: "x",
    });
    expectQuerystringError(() =>
      projectQuerystring(searchRequest("?foo=x&api_key=secret"), {
        ...FORM_QUERYSTRING,
        credentialNames: [],
      }),
    );
  });

  test("a form skips an empty segment and reads a segment without = as an empty value", () => {
    const withDebug = {
      ...FORM_QUERYSTRING,
      fields: [...FORM_QUERYSTRING.fields, formField("debug", STRING_SHAPE)],
    } as const satisfies QuerystringDescriptor;
    assert.deepEqual(projectQuerystring(searchRequest("?foo=x&"), FORM_QUERYSTRING), {
      foo: "x",
    });
    assert.deepEqual(projectQuerystring(searchRequest("?&foo=x&&bar=true"), FORM_QUERYSTRING), {
      foo: "x",
      bar: true,
    });
    assert.deepEqual(projectQuerystring(searchRequest("?foo=x&debug"), withDebug), {
      foo: "x",
      debug: "",
    });
    // A segment without `=` is still a field, so an undeclared one is refused as any undeclared field is.
    assert.throws(
      () => projectQuerystring(searchRequest("?foo=x&debug"), FORM_QUERYSTRING),
      (error: unknown) => {
        assert.ok(error instanceof OastsHandlerError);
        assert.equal(error.code, "parameter-decode");
        assert.ok(error.cause instanceof Error);
        assert.equal(error.cause.message, "form body carries an undeclared field");
        return true;
      },
    );
  });

  test("JSON is the whole query string, parsed and checked against its shape", () => {
    const value = { numbers: [1, 2], flag: null };
    assert.equal(jsonQuerystring(value), "%7B%22numbers%22%3A%5B1%2C2%5D%2C%22flag%22%3Anull%7D");
    assert.deepEqual(
      projectQuerystring(
        searchRequest("?%7B%22numbers%22%3A%5B1%2C2%5D%2C%22flag%22%3Anull%7D"),
        JSON_QUERYSTRING,
      ),
      value,
    );
    expectQuerystringError(() =>
      projectQuerystring(searchRequest("?%7B%22numbers%22%3A%22x%22%7D"), JSON_QUERYSTRING),
    );
    expectQuerystringError(() => projectQuerystring(searchRequest("?%7B"), JSON_QUERYSTRING));
  });

  test("text is the whole query string percent-decoded, a plus included", () => {
    assert.equal(textQuerystring("div > p+q"), "div%20%3E%20p+q");
    assert.equal(
      projectQuerystring(searchRequest("?div%20%3E%20p+q"), TEXT_QUERYSTRING),
      "div > p+q",
    );
    // A percent-encoded triple the client passes through is decoded here like any other.
    assert.equal(textQuerystring("x=%41"), "x=%41");
    assert.equal(projectQuerystring(searchRequest("?x=%41"), TEXT_QUERYSTRING), "x=A");
    expectQuerystringError(() =>
      projectQuerystring(searchRequest("?b"), {
        ...TEXT_QUERYSTRING,
        shape: { kind: "string", enum: ["a"] },
      }),
    );
  });

  test("text over a schema that admits null is still the string, typed without null", () => {
    const nullable = {
      ...TEXT_QUERYSTRING,
      shape: { kind: "nullable", value: STRING_SHAPE },
    } as const satisfies QuerystringDescriptor;
    // The annotation is the type-level half: it compiles only while a text projection excludes null.
    const projected: string = projectQuerystring(searchRequest("?null"), nullable);
    assert.equal(projected, "null");
    assert.equal(projectQuerystring(searchRequest(""), nullable), "");
  });

  test("an empty query string is an absent querystring when optional and its empty value when required", () => {
    assert.equal(projectQuerystring(searchRequest(""), JSON_QUERYSTRING), undefined);
    assert.equal(projectQuerystring(searchRequest("?"), JSON_QUERYSTRING), undefined);
    expectQuerystringError(() =>
      projectQuerystring(searchRequest(""), { ...JSON_QUERYSTRING, required: true }),
    );
    // The client sends no query string for a required form whose fields are all absent, or for a required empty text.
    assert.deepEqual(projectQuerystring(searchRequest(""), FORM_QUERYSTRING), {});
    assert.equal(projectQuerystring(searchRequest(""), TEXT_QUERYSTRING), "");
    assert.equal(
      projectQuerystring(searchRequest(""), { ...TEXT_QUERYSTRING, required: false }),
      undefined,
    );
    expectQuerystringError(() =>
      projectQuerystring(searchRequest(""), {
        ...FORM_QUERYSTRING,
        fields: [{ ...formField("foo", STRING_SHAPE), required: true }],
      }),
    );
  });

  test("an optional form carrying only a query API key is absent", () => {
    const optional = { ...FORM_QUERYSTRING, required: false } as const;
    assert.equal(projectQuerystring(searchRequest("?api_key=secret"), optional), undefined);
    assert.equal(projectQuerystring(searchRequest(""), optional), undefined);
    assert.deepEqual(projectQuerystring(searchRequest("?foo=x&api_key=secret"), optional), {
      foo: "x",
    });
  });
});
