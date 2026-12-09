// Relative `.ts` import suffixes are contractual: the Rust embedding engine rewrites them to the configured emit extension.
import {
  TransformError,
  unwrap,
  type RequestPhaseFailure,
  type ResponseMeta,
  type ResponsePhaseFailure,
  type SuccessEnvelope,
  type UnknownHttpError,
} from './result.ts';
import {
  EncodeError,
  encodeComponent,
  encodeFormUrlencodedBody,
  encodeMultipart,
  parseMediaType,
  serializeMediaType,
  serializeQueryFormExplode,
  validMultipartBoundary,
  type LosslessJsonParseReviver,
  type MultipartPart,
  type MultipartResponsePlan,
  type ParamPrimitive,
  type ParamValue,
  type ParsedMediaType,
  type PositionalPartNaming,
  type PositionalResponsePartPlan,
  type PositionalResponsePlan,
  type UrlencodedField,
  type UrlencodedStyleField,
} from './serialize.ts';

//#region oxs:auth
export type AuthContext<Scope extends string = string> = { readonly operationId: string; readonly scheme: string; readonly scopes: readonly Scope[]; readonly url: string };
export type BasicCredential = { readonly username: string; readonly password: string };
export type HttpSchemeCredential = { readonly credentials: string };
export const AmbientCookieCredential: unique symbol = Symbol('AmbientCookieCredential');
// TLS happens below HTTP; Node users thread client cert/key through a custom fetch/dispatcher via the transport fetch/init override.
export const AmbientClientCertificate: unique symbol = Symbol('AmbientClientCertificate');
export type AuthCredential = string | BasicCredential | HttpSchemeCredential | typeof AmbientCookieCredential | typeof AmbientClientCertificate;
export type AuthProvider<Scope extends string = string> = (context: AuthContext<Scope>) => AuthCredential | null | Promise<AuthCredential | null>;
export type AuthProviders<S extends string = never> = Readonly<Record<S, AuthProvider>>;
export type AuthOverrides = 'anonymous' | Readonly<Record<string, AuthCredential>>;
//#endregion

export type TransportConfig<S extends string = never> = {
  baseUrl?: string;                                   // generated as REQUIRED when runtime URL resolution needs it
  serverVariables?: Readonly<Record<string, string>>;
  auth?: AuthProviders<S>;                            // generated scheme-name-keyed provider map
  headers?: HeadersInit;                              // transport default headers
  fetch?: (request: Request, extensions?: Readonly<Record<string, unknown>>) => Promise<Response>;  // injection seam: final Request + platform-extension sidecar
  middleware?: readonly Middleware[];                 // registration order
  credentials?: RequestCredentials;
};

export type OperationContext = {
  readonly operationId: string;
  readonly method: string;
  readonly url: URL;                                  // the resolved request URL
  readonly selectedAuth: readonly string[] | null;    // scheme names of the selected security alternative; null before selection or for anonymous — never a secret value
};

export type CallOptions = {
  auth?: AuthOverrides;
  headers?: HeadersInit;
  signal?: AbortSignal;
  fetchOptions?: Omit<RequestInit, 'method' | 'body' | 'headers' | 'signal'> & Record<string, unknown>;
};

export type Middleware = {
  onRequest?: (request: Request, context: OperationContext) => Request | void | Promise<Request | void>;
  onResponse?: (response: Response, context: OperationContext) => Response | void | Promise<Response | void>;
};

export type Transport<S extends string = never> = Readonly<{
  baseUrl: string | undefined;
  serverVariables: Readonly<Record<string, string>> | undefined;
  auth: AuthProviders<S> | undefined;
  headers: readonly (readonly [string, string])[];
  fetch: TransportConfig<S>['fetch'];
  middleware: readonly Middleware[];
  credentials: RequestCredentials | undefined;
}>;

function freezeRecord<Key extends string, Value>(
  value: Readonly<Record<Key, Value>> | undefined,
): Readonly<Record<Key, Value>> | undefined {
  if (value === undefined) {
    return undefined;
  }
  return Object.freeze({ ...value });
}

function normalizeBaseUrl(baseUrl: string | undefined): string | undefined {
  if (baseUrl === undefined) {
    return undefined;
  }
  if (!URL.canParse(baseUrl)) {
    throw new TypeError('baseUrl must be an absolute URL');
  }
  return baseUrl;
}

function normalizeHeaders(headers: HeadersInit | undefined): readonly (readonly [string, string])[] {
  const normalized = new Headers(headers);
  return Object.freeze(
    Array.from(normalized, ([name, value]) => Object.freeze([name, value] as const)),
  );
}

export function createTransport<S extends string = never>(config: TransportConfig<S>): Transport<S> {
  return Object.freeze({
    baseUrl: normalizeBaseUrl(config.baseUrl),
    serverVariables: freezeRecord(config.serverVariables),
    auth: freezeRecord(config.auth),
    headers: normalizeHeaders(config.headers),
    fetch: config.fetch,
    middleware: Object.freeze([...(config.middleware ?? [])]),
    credentials: config.credentials,
  });
}

export type PathPart =
  | { readonly kind: 'literal'; readonly text: string }
  | { readonly kind: 'param'; readonly name: string };

type ParamSerializer = {
  bivarianceHack(name: string, value: ParamValue, allowReserved: boolean): string;
}['bivarianceHack'];

// A content JSON serializer receives the raw typed value (any JSON) rather than a flat `ParamValue`,
// so it takes `unknown` and stringifies internally. The bivariance hack keeps it interchangeable
// with `ParamSerializer` at assignment.
type ContentParamSerializer = {
  bivarianceHack(name: string, value: unknown, allowReserved: boolean): string;
}['bivarianceHack'];

type ParamPlanBase = {
  readonly name: string;
  readonly location: 'path' | 'query' | 'header' | 'cookie';
  readonly required: boolean;
  readonly allowReserved: boolean;
};

// Discriminated by the presence of `content` (like `UrlencodedFieldPlan`): the flag ships only on
// content JSON parameters, keeping every other param descriptor byte-identical. Its serializer takes
// the raw typed value, so the transport forwards it without the `ParamValue` guard.
export type ParamPlan =
  | (ParamPlanBase & { readonly serialize: ParamSerializer })
  | (ParamPlanBase & { readonly serialize: ContentParamSerializer; readonly content: true });

// Discriminated by property presence (`'payloads' in field`) rather than a `kind` tag like every
// other descriptor union: a tag string would ship in the descriptor bytes of every generated
// client, and these urlencoded field descriptors are emitted per field. Size over the tagging
// convention, on purpose. `UrlencodedField` in serialize.ts makes the same tradeoff (`"json" in`).
// The style member derives from serialize.ts's field so the union is spelled once.
export type UrlencodedFieldPlan =
  | {
      readonly name: string;
      readonly required: boolean;
      readonly style?: UrlencodedStyleField['style'];
      readonly explode?: boolean;
      readonly allowReserved?: boolean;
    }
  | {
      readonly name: string;
      readonly required: boolean;
      readonly payloads: readonly ('json' | 'text')[];
      readonly contentType?: { readonly kind: 'selected'; readonly admitted: readonly string[] };
    };

export type MultipartContentTypePolicy =
  | { readonly kind: 'none' }
  | { readonly kind: 'fixed'; readonly value: string }
  | {
      readonly kind: 'selected';
      readonly admitted: readonly string[];
      // Index-aligned with `admitted`: whether the caller's bytes under that media are a multipart body oasts does not frame, whose boundary the caller's `contentType` names.
      readonly callerBoundary?: readonly boolean[];
    }
  // A part whose schema admits both a value with a text form and an object or array: its media follows the value, `json` for an object or array and `text` for anything else, and the caller never selects it.
  | { readonly kind: 'by-value'; readonly text: string; readonly json: string };

// A part whose body is a single value, serialized by its payload kind.
type MultipartValueContent = {
  readonly payload: 'json' | 'text' | 'binary';
  // Per-admitted-media payload kinds, index-for-index with contentType.admitted. Emitted for wrapped
  // fields whose caller may pick any admitted media: the selected index chooses the payload kind so
  // the part Content-Type and body serialization agree. Absent for style/fixed single-media fields,
  // which have exactly one payload kind (`payload`).
  readonly payloads?: readonly ('json' | 'text' | 'binary')[];
  readonly contentType: MultipartContentTypePolicy;
};

// An OpenAPI 3.2 part whose body is a multipart body of its own (§4.15.2), framed under its one declared `multipart/*` media type with a boundary of its own: by position for an array value, or by name for an object value under `multipart/form-data`.
type MultipartNestedContent = {
  readonly payload: 'multipart';
  readonly contentType: { readonly kind: 'fixed'; readonly value: string };
  readonly nested: NestedMultipartPlan;
};

export type NestedMultipartPlan = PositionalMultipartPlan | readonly MultipartFieldPlan[];

// A part's or an item's codec, run on its value before `JSON.stringify` writes it. The declaration lives on a method, so its parameter is compared bivariantly: a generated codec names the application type of the slot it converts, while the encoder hands it the caller's value as `unknown`.
type ValueEncoderHost = {
  encode(value: unknown): unknown;
};

export type ValueEncoder = ValueEncoderHost['encode'];

export type MultipartFieldPlan = {
  readonly name: string;
  readonly required: boolean;
  readonly repeated: boolean;
  readonly wrapper: boolean;
  readonly filename: boolean;
  // Present where the part's value reaches an int64 and the part can be sent as JSON: run on the part body only when the chosen payload is JSON, so a value sent as text keeps its digits as `String` writes them.
  readonly encode?: ValueEncoder;
} & (MultipartValueContent | MultipartNestedContent);

export type PositionalPartPlan = {
  readonly naming: PositionalPartNaming;
  // Whether the element is a `{ body, contentType?, headers? }` wrapper, independent of the content-type policy: a part whose media the caller selects, or that carries part headers. Under a fixed policy the wrapper's contentType is not read.
  readonly wrapper: boolean;
  // The part headers the caller supplies in the wrapper's `headers`, written in this order.
  readonly headers?: readonly { readonly name: string; readonly required: boolean }[];
  // Whether a named or caller-named binary part sends a filename, as a multipart field does.
  readonly filename?: boolean;
  // Present where the part's value reaches an int64 and the part can be sent as JSON, as a multipart field's is.
  readonly encode?: ValueEncoder;
} & (MultipartValueContent | MultipartNestedContent);

// One part per item of the caller's array, in order: `prefix[i]` for the leading items, then `rest` for every later one, or no later item when it is null.
export type PositionalMultipartPlan = {
  readonly prefix: readonly PositionalPartPlan[];
  readonly rest: PositionalPartPlan | null;
  readonly required: number;
};

// A request body ships its encoder rather than a `kind` tag, for the same reason a multipart
// response entry ships its decoder (see `MultipartResponseDecoder`): a tag would force `execute` to
// name every branch statically, so every generated client — JSON body, no body at all — would carry
// the multipart and urlencoded encoders. Reached only through the descriptor, an operation links the
// one encoder it declares and a bodyless operation links none.
// A content-discriminated body passes the caller's selected concrete media type as `mediaType`; an encoder that frames the body itself builds its Content-Type from it, and every other encoder ignores it.
export type BodyEncoder = (input: unknown, mediaType?: string) => Promise<SerializedBody>;

// Only `undefined` is an absent body: `null` is a value, and a JSON body sends it as `null`.
// Every encoder refuses an absent body, so a required body left out by a cast or plain JS fails here rather than inside the encoder's own check, and an optional body is the one `optionalBody` lets through.
function assertBodyPresent(input: unknown): void {
  if (input === undefined) {
    throw new TypeError('required request body is missing');
  }
}

const ABSENT_BODY: SerializedBody = { body: null, contentType: null };

/** The body of an operation whose request body is optional: omitted, it sends no content and no Content-Type, and the encoder never runs. */
export function optionalBody(encode: BodyEncoder): BodyEncoder {
  return (input, mediaType) =>
    input === undefined ? Promise.resolve(ABSENT_BODY) : encode(input, mediaType);
}

// The non-exact half of the response-key space, statically known to the runtime. Keeping it a
// literal space rather than plain `string` is what keeps an `outcome` check narrowing: no failure
// tag and no `'unmatched'` is assignable to it, so testing for one eliminates the HTTP arms.
export type ResponseRangeKey = `${number}XX` | 'default';

// A multipart response entry ships its decoder alongside its plan instead of a tag string, so the
// decoder is reachable only from the descriptors that declare one. A tag would force the transport
// to import it statically, and every generated client — multipart response or not — would carry the
// parser. `decode` is always `decodeMultipartResponse`; keeping it a descriptor field rather than a
// transport import is the whole point.
// `lossless` is present where a part's plan carries a hook: each JSON part is parsed again with it, as a part stream's is, and the hook receives that lossless value.
export type MultipartResponseDecoder = {
  readonly decode: (
    bytes: Uint8Array,
    parameters: ParsedMediaType['parameters'],
    plan: MultipartResponsePlan,
    lossless?: LosslessJsonParseReviver | null,
  ) => Readonly<Record<string, unknown>>;
  readonly plan: MultipartResponsePlan;
  readonly lossless?: LosslessJsonParseReviver | null;
};

// An OpenAPI 3.2 multipart response decoded by position, shipped as its decoder for the reason a `multipart/form-data` one is, and told apart from it by the property it carries, so existing descriptors stay as they are. `decodeParts` is always `decodePositionalMultipartResponse`.
export type PositionalMultipartResponseDecoder = {
  readonly decodeParts: (
    bytes: Uint8Array,
    parameters: ParsedMediaType['parameters'],
    plan: PositionalResponsePlan,
    lossless?: LosslessJsonParseReviver | null,
  ) => readonly unknown[];
  readonly plan: PositionalResponsePlan;
  readonly lossless?: LosslessJsonParseReviver | null;
};

// A streaming response entry ships its reader for the same reason a multipart one ships its
// decoder, and is discriminated by the property it carries rather than by a tag: adding a tag to
// `MultipartResponseDecoder` would churn every already-emitted client for a distinction only these
// two new arms need. `sse` is always `decodeSseStream` and `raw` always `readRawStream`; both stay
// descriptor fields so a client with no streaming response links neither.
// The per-event hook's declaration lives on a method, so its parameter is compared bivariantly:
// what the parser hands the hook is one `JSON.parse` result, which is `unknown`, while a hook that
// converts names the wire type its schema declares. That is the same claim `execute<…ResultWire>`
// already makes about a buffered body, made in the one place the two surfaces meet — and the hook's
// own validator is what checks it whenever response validation is on.
// A decoder whose entry carries `lossless` calls the hook with a second argument, the same item parsed again with that reviver, which the generated hook hands its `revive*` codec.
type SseEventHookHost = {
  hook(data: unknown, lossless?: unknown): unknown;
};

export type SseEventHook = SseEventHookHost['hook'];

export type SseResponseDecoder = {
  // In text mode the parser yields whatever the hook returns for the whole event, so the item type is not an event in general.
  readonly sse: (
    body: ReadableStream<Uint8Array>,
    signal: AbortSignal,
    onEvent: SseEventHook | null,
    data: 'json' | 'text',
    onFrame: SseEventHook | null,
    lossless?: LosslessJsonParseReviver | null,
  ) => AsyncIterable<unknown>;
  // The generated per-event validate-then-convert pipeline, or null when the operation declares
  // neither. It rides the descriptor because the parser knows nothing of schemas.
  readonly onEvent: SseEventHook | null;
  // Present when each event's data is the raw field text rather than a JSON document; absent means JSON.
  readonly data?: 'text';
  // The check of each framed event's envelope, run before its data is decoded; absent means none, and its return value is ignored.
  readonly onFrame?: SseEventHook | null;
  // Present where the event data reaches an int64: each JSON data is parsed again with it and `onEvent` receives that lossless value as its second argument, the plain parse itself where the reviver is `null`.
  readonly lossless?: LosslessJsonParseReviver | null;
};

// A JSON Lines or JSON text sequence response, shipped as its decoder for the reason an SSE one is.
// `sequence` is always `decodeJsonSequence`, and `onItem` is the per-item hook, compared bivariantly like the SSE one.
export type SequenceResponseDecoder = {
  readonly sequence: (
    body: ReadableStream<Uint8Array>,
    signal: AbortSignal,
    framing: 'json-lines' | 'json-seq',
    onItem: SseEventHook | null,
    onSkip: ((record: string, cause: unknown) => void) | null,
    lossless?: LosslessJsonParseReviver | null,
  ) => AsyncIterable<unknown>;
  readonly framing: 'json-lines' | 'json-seq';
  readonly onItem: SseEventHook | null;
  // Present where the item reaches an int64, as an SSE decoder's is.
  readonly lossless?: LosslessJsonParseReviver | null;
};

// An OpenAPI 3.2 multipart response streamed part by part (`itemSchema`), shipped as its decoder for the reason a JSON sequence is, and told apart by the property it carries.
// Every part decodes under `slot`, as the rest slot of a body decoded by position does, and a part body longer than `limit` bytes fails the stream.
export type MultipartStreamPlan = {
  readonly slot: PositionalResponsePartPlan;
  readonly limit: number;
};

// `multipartStream` is always `decodeMultipartStream`. It takes the received media parameters because the boundary lives there, and throws before returning the iterable when they carry none.
export type MultipartStreamResponseDecoder = {
  readonly multipartStream: (
    body: ReadableStream<Uint8Array>,
    signal: AbortSignal,
    parameters: ParsedMediaType['parameters'],
    plan: MultipartStreamPlan,
    onItem: SseEventHook | null,
    lossless?: LosslessJsonParseReviver | null,
  ) => AsyncIterable<unknown>;
  readonly plan: MultipartStreamPlan;
  readonly onItem: SseEventHook | null;
  // Present where the item reaches an int64, as an SSE decoder's is; a part decoded as JSON is parsed again with it, and any other part's lossless value is its decoded value.
  readonly lossless?: LosslessJsonParseReviver | null;
};

export type RawResponseDecoder = {
  readonly raw: (
    body: ReadableStream<Uint8Array>,
    signal: AbortSignal,
  ) => ReadableStream<Uint8Array>;
};

// Like an SSE event hook, a generated reviver names the wire type its schema declares while the
// transport crosses that boundary with a JSON.parse result. The method extraction keeps that
// schema-specific parameter bivariant without weakening either side to an unchecked cast.
type LosslessJsonReviverHost = {
  revive(value: unknown, lossless: unknown): unknown;
};

type LosslessJsonReviver = LosslessJsonReviverHost['revive'];

// A JSON body an int64 reaches, told apart from the other decoders by `revive`. The body is parsed again with `lossless` and both parses go to `revive`; a `null` reviver, on a runtime whose `JSON.parse` gives no `context.source`, skips the second parse and the revive, so the plain parse decodes as it would with no reviver at all.
export type LosslessJsonResponseDecoder = {
  readonly lossless: LosslessJsonParseReviver | null;
  readonly revive: LosslessJsonReviver;
};

export type ResponseMediaDecoder =
  | 'json'
  | 'text'
  | 'binary'
  | LosslessJsonResponseDecoder
  | MultipartResponseDecoder
  | PositionalMultipartResponseDecoder
  | SseResponseDecoder
  | SequenceResponseDecoder
  | MultipartStreamResponseDecoder
  | RawResponseDecoder;

function isStreamingResponseDecoder(
  decoder: ResponseMediaDecoder,
): decoder is
  | SseResponseDecoder
  | SequenceResponseDecoder
  | MultipartStreamResponseDecoder
  | RawResponseDecoder {
  return (
    typeof decoder !== 'string' &&
    ('sse' in decoder || 'sequence' in decoder || 'multipartStream' in decoder || 'raw' in decoder)
  );
}

// Cancelling a body nothing will read can reject, and that rejection says nothing the failure being returned does not.
const IGNORE_BODY_CANCEL_FAILURE = (): void => {};

export type ResponsePlan = {
  readonly match: string;
  readonly kind: 'exact' | 'range' | 'default';
  readonly status: number | null;
  readonly bodyless: boolean;
  readonly media: readonly (readonly [string, ResponseMediaDecoder])[];
  readonly hasContentTypeDiscriminant: boolean;
};

export type ServerTemplate = {
  readonly url: string;
  readonly variables: readonly (readonly [string, string])[];
};

// Turns an OpenAPI 3.2 `in: querystring` value into the whole query string, chosen by the parameter's content media type. Shipped as a function for the reason `BodyEncoder` is: only an operation that declares a querystring links an encoder.
export type QuerystringEncoder = (value: unknown) => string;

export type QuerystringPlan = {
  readonly required: boolean;
  readonly encode: QuerystringEncoder;
};

export type OperationDescriptor = {
  readonly operationId: string;
  readonly method: string;
  readonly path: readonly (readonly PathPart[])[];
  readonly params: readonly ParamPlan[];
  // Present only on an operation with a querystring parameter, so every other descriptor keeps its bytes.
  readonly querystring?: QuerystringPlan;
  readonly body: BodyEncoder | null;
  readonly accept: string | null;
  readonly credentialHeaders: readonly string[];
  // The cookie API keys the operation's security reaches, present only beside a `style: cookie` parameter, whose object keys could otherwise name one.
  readonly credentialCookies?: readonly string[];
  readonly security: AuthResolver | null;
  readonly responses: readonly ResponsePlan[];
  readonly baseUrl:
    | { readonly kind: 'runtime' }
    | { readonly kind: 'literal'; readonly value: string }
    | {
        readonly kind: 'server';
        readonly index: number;
        readonly servers: readonly ServerTemplate[];
      };
  readonly fetchDefaults: Readonly<Record<string, unknown>>;
};

// The erased mirror of a generated operation's result union: same arms, with each operation's
// declared-key literals widened to `number | string` and its payloads to `unknown`. The precise
// shape lives in the generated module, which passes it through the `execute<Result>` overload.
export type ExecutionResult =
  | {
      readonly outcome: number | ResponseRangeKey;
      readonly ok: true;
      readonly status: number;
      readonly data: unknown;
      readonly contentType?: string;
      readonly meta: ResponseMeta;
    }
  | {
      readonly outcome: number | ResponseRangeKey;
      readonly ok: false;
      readonly status: number;
      readonly error: unknown;
      readonly contentType?: string;
      readonly meta: ResponseMeta;
    }
  | {
      readonly outcome: 'unmatched';
      readonly ok: false;
      readonly status: number;
      readonly error: UnknownHttpError;
      readonly meta: ResponseMeta;
    }
  | ResponsePhaseFailure<number | ResponseRangeKey>
  | RequestPhaseFailure;

// The `outcome` a matched branch is keyed on: the wire status for an exact declared key (the one
// plan kind carrying one), the declared key itself otherwise. A range key is rebuilt from its
// leading digit rather than passed through, because `plan.match` is a plain string and rebuilding
// is what establishes the literal type — no assertion involved.
function responseOutcome(plan: ResponsePlan): number | ResponseRangeKey {
  if (plan.status !== null) {
    return plan.status;
  }
  return plan.kind === 'range' ? `${Number(plan.match[0])}XX` : 'default';
}

// A fired `AbortSignal.timeout(ms)` rejects with a DOMException named TimeoutError; every other
// abort — including `controller.abort(reason)` with an arbitrary reason — is a cancellation. The
// test reads the reason's shape, never which API produced the signal, so a manually constructed
// TimeoutError classifies as a timeout and a polyfill throwing a plain Error does not.
function isTimeoutReason(reason: unknown): boolean {
  return reason instanceof DOMException && reason.name === 'TimeoutError';
}

export type SerializedBody = {
  readonly body: BodyInit | null;
  readonly contentType: string | null;
  // Set only by a streaming body. Fetch requires `duplex` exactly when the body is a stream, so it
  // travels with the body that needs it rather than being something a caller has to know to pass.
  readonly duplex?: 'half';
  // Set only by a body framed from the caller's items: closes their source, for a call that ends before fetch resolves.
  readonly release?: () => void;
};

type MultipartWrapper = {
  readonly body: unknown;
  readonly contentType: unknown;
  readonly filename: unknown;
};

const UTF8_ENCODER = new TextEncoder();
const STANDARD_FETCH_OPTIONS = new Set([
  'cache',
  'credentials',
  'integrity',
  'keepalive',
  'mode',
  'redirect',
  'referrer',
  'referrerPolicy',
  'priority',
  'duplex',
]);
const FORBIDDEN_HEADER_NAMES = new Set([
  'accept-charset',
  'accept-encoding',
  'access-control-request-headers',
  'access-control-request-method',
  'connection',
  'content-length',
  'cookie',
  'cookie2',
  'date',
  'dnt',
  'expect',
  'host',
  'keep-alive',
  'origin',
  'referer',
  'set-cookie',
  'te',
  'trailer',
  'transfer-encoding',
  'upgrade',
  'via',
]);
const METHOD_OVERRIDE_HEADERS = new Set([
  'x-http-method',
  'x-http-method-override',
  'x-method-override',
]);
const FORBIDDEN_OVERRIDE_VALUES = new Set(['connect', 'trace', 'track']);

function isRecord(value: unknown): value is Readonly<Record<string, unknown>> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

// A security requirement member carries its own credential serializer instead of a scheme-kind tag,
// for the same reason the body carries its encoder: a tag would make `serializeSelectedAuth` name
// every scheme statically, so a bearer-only client would still link RFC 7617 basic encoding, the
// query-key percent encoder and the ambient-credential sentinels. `param` is the declared API key
// parameter name and `scheme` the generic HTTP auth-scheme token; each applier reads the one it needs.
export type SecurityUse = {
  readonly name: string;
  readonly scopes: readonly string[];
  readonly apply: CredentialApplier;
  readonly param?: string;
  readonly scheme?: string;
};

/** What one credential puts on the request. An ambiently delivered credential contributes neither. */
export type AppliedCredential = {
  readonly headers?: readonly (readonly [string, string])[];
  // [declared parameter name, already-percent-encoded `name=value` component]
  readonly query?: readonly (readonly [string, string])[];
};

/** Validates one credential and says what it contributes, or returns the failure message. */
export type CredentialApplier = (
  use: SecurityUse,
  credential: unknown,
) => AppliedCredential | string;

// What `execute` needs back from an operation's security requirement: the credential headers to
// merge, and the scheme names the selected alternative used (null when the call went out
// anonymous) for the middleware context. A failure short-circuits the whole request.
export type AuthResolution =
  | {
      readonly kind: 'resolved';
      readonly headers: readonly (readonly [string, string])[];
      readonly selected: readonly string[] | null;
    }
  | { readonly kind: 'failure'; readonly result: RequestPhaseFailure };

// An operation's security requirement ships as a resolver rather than the alternatives table, for
// the same reason its body ships as an encoder: selection and credential serialization would
// otherwise be named statically by `execute`, so an operation with no security requirement at all
// would still link provider selection, RFC 6750 token validation, RFC 7617 basic encoding and the
// rest. `descriptor.security` is null for such an operation and nothing above is reachable.
export type AuthResolver = (
  transport: Transport,
  operationId: string,
  options: CallOptions | undefined,
  url: URL,
) => Promise<AuthResolution>;

/** Resolves a credential for the first satisfiable alternative, in declared order. */
export function authAlternatives(
  alternatives: readonly (readonly SecurityUse[])[],
): AuthResolver {
  return async (transport, operationId, options, url) => {
    const selection = await selectAuth(transport, alternatives, operationId, options, url);
    if (selection.kind === 'failure') {
      return selection;
    }
    const members = selection.kind === 'selected' ? selection.members : [];
    const serialized = serializeSelectedAuth(url, members);
    if (typeof serialized === 'string') {
      return {
        kind: 'failure',
        result: authFailureResult(serialized, selection.triedAlternatives),
      };
    }
    return {
      kind: 'resolved',
      headers: serialized.headers,
      selected: selection.kind === 'selected'
        ? selection.members.map((member) => member.use.name)
        : null,
    };
  };
}

type SelectedAuthMember = {
  readonly use: SecurityUse;
  readonly credential: unknown;
};

type AuthSelection =
  | {
      readonly kind: 'selected';
      readonly members: readonly SelectedAuthMember[];
      readonly triedAlternatives: readonly (readonly string[])[];
    }
  | {
      readonly kind: 'anonymous';
      readonly triedAlternatives: readonly (readonly string[])[];
    }
  | {
      readonly kind: 'failure';
      readonly result: RequestPhaseFailure;
    };

type AuthSource =
  | { readonly kind: 'per-call'; readonly use: SecurityUse; readonly credential: unknown }
  | { readonly kind: 'provider'; readonly use: SecurityUse; readonly provider: unknown }
  | { readonly kind: 'missing'; readonly use: SecurityUse };

type AvailableAuthSource = Exclude<AuthSource, { readonly kind: 'missing' }>;

function authFailureResult(
  message: string,
  triedAlternatives: readonly (readonly string[])[],
): RequestPhaseFailure {
  return { outcome: 'auth', ok: false, message, triedAlternatives };
}

function providerAuthFailureResult(
  message: string,
  triedAlternatives: readonly (readonly string[])[],
  cause: unknown,
): RequestPhaseFailure {
  return { outcome: 'auth', ok: false, message, triedAlternatives, cause };
}

function isAuthProvider(value: unknown): value is AuthProvider {
  return typeof value === 'function';
}

function configuredProvider<S extends string>(
  providers: AuthProviders<S> | undefined,
  name: string,
): { readonly found: false } | { readonly found: true; readonly provider: unknown } {
  if (providers === undefined || !Object.hasOwn(providers, name)) {
    return { found: false };
  }
  return { found: true, provider: Reflect.get(providers, name) };
}

function perCallAuth(options: CallOptions | undefined): Readonly<Record<string, unknown>> | undefined {
  return isRecord(options?.auth) ? options.auth : undefined;
}

function alternativeNames(alternative: readonly SecurityUse[]): readonly string[] {
  return alternative.map((use) => use.name);
}

function authSource<S extends string>(
  transport: Transport<S>,
  perCall: Readonly<Record<string, unknown>> | undefined,
  use: SecurityUse,
): AuthSource {
  if (perCall !== undefined && Object.hasOwn(perCall, use.name)) {
    return { kind: 'per-call', use, credential: perCall[use.name] };
  }
  const provider = configuredProvider(transport.auth, use.name);
  return !provider.found
    ? { kind: 'missing', use }
    : { kind: 'provider', use, provider: provider.provider };
}

async function selectAuth(
  transport: Transport,
  security: readonly (readonly SecurityUse[])[],
  operationId: string,
  options: CallOptions | undefined,
  url: URL,
): Promise<AuthSelection> {
  const perCall = perCallAuth(options);
  for (const [index, alternative] of security.entries()) {
    if (
      alternative.length !== 0 &&
      perCall !== undefined &&
      alternative.every((use) => Object.hasOwn(perCall, use.name))
    ) {
      return {
        kind: 'selected',
        members: alternative.map((use) => ({ use, credential: perCall[use.name] })),
        triedAlternatives: security
          .slice(0, index + 1)
          .filter((candidate) => candidate.length !== 0)
          .map(alternativeNames),
      };
    }
  }

  const triedAlternatives: (readonly string[])[] = [];
  // The anonymous fallback needs to know whether ANY member of ANY credentialed alternative had
  // a source — including members after a missing one — so a missing member marks the alternative
  // ineligible without ending the presence scan.
  let sawAnySource = false;
  for (const alternative of security) {
    if (alternative.length === 0) {
      continue;
    }
    triedAlternatives.push(alternativeNames(alternative));
    const sources: AvailableAuthSource[] = [];
    let eligible = true;
    for (const use of alternative) {
      const source = authSource(transport, perCall, use);
      if (source.kind === 'missing') {
        eligible = false;
        continue;
      }
      sawAnySource = true;
      sources.push(source);
    }
    if (!eligible) {
      continue;
    }
    const members: SelectedAuthMember[] = [];
    let satisfied = true;
    for (const source of sources) {
      if (source.kind === 'per-call') {
        members.push({ use: source.use, credential: source.credential });
        continue;
      }
      if (!isAuthProvider(source.provider)) {
        return {
          kind: 'failure',
          result: authFailureResult(
            `Authentication provider for ${source.use.name} is not callable`,
            triedAlternatives,
          ),
        };
      }
      const context: AuthContext = Object.freeze({
        operationId,
        scheme: source.use.name,
        scopes: source.use.scopes,
        url: url.toString(),
      });
      let credential: unknown;
      try {
        credential = await source.provider(context);
      } catch (cause) {
        return {
          kind: 'failure',
          result: providerAuthFailureResult(
            `Authentication provider for ${source.use.name} failed`,
            triedAlternatives,
            cause,
          ),
        };
      }
      if (credential === null) {
        satisfied = false;
        break;
      }
      members.push({ use: source.use, credential });
    }
    if (satisfied) {
      return { kind: 'selected', members, triedAlternatives };
    }
  }

  const anonymousCount = security.filter(
    (alternative) => alternative.length === 0,
  ).length;
  if (anonymousCount > 0 && (!sawAnySource || options?.auth === 'anonymous')) {
    return { kind: 'anonymous', triedAlternatives };
  }
  return {
    kind: 'failure',
    result: authFailureResult('No security alternative could be satisfied', triedAlternatives),
  };
}

function isBasicCredential(value: unknown): value is BasicCredential {
  return isRecord(value) &&
    typeof value['username'] === 'string' &&
    typeof value['password'] === 'string';
}

function isHttpSchemeCredential(value: unknown): value is HttpSchemeCredential {
  return isRecord(value) && typeof value['credentials'] === 'string';
}

function utf8Base64(value: string): string {
  let bytes = '';
  for (const byte of UTF8_ENCODER.encode(value)) {
    bytes += String.fromCharCode(byte);
  }
  return btoa(bytes);
}

function containsBasicControl(value: string): boolean {
  for (let index = 0; index < value.length; index += 1) {
    const code = value.charCodeAt(index);
    if (code <= 0x1f || code === 0x7f) {
      return true;
    }
  }
  return false;
}

function containsHeaderControl(value: string): boolean {
  for (let index = 0; index < value.length; index += 1) {
    const code = value.charCodeAt(index);
    if (code === 0 || code === 0x0a || code === 0x0d) {
      return true;
    }
  }
  return false;
}

type SerializedAuth = {
  readonly headers: readonly (readonly [string, string])[];
};

/** RFC 6750 bearer tokens — HTTP bearer, OAuth 2.0 and OpenID Connect serialize identically. */
export function bearerCredential(use: SecurityUse, credential: unknown): AppliedCredential | string {
  if (typeof credential !== 'string' || !/^[A-Za-z0-9._~+/-]+=*$/u.test(credential)) {
    return `Authentication scheme ${use.name} requires an RFC 6750 b64token`;
  }
  return { headers: [['Authorization', `Bearer ${credential}`]] };
}

/** RFC 7617 basic credentials: NFC normalize, reject control characters and a colon, then Base64. */
export function basicCredential(use: SecurityUse, credential: unknown): AppliedCredential | string {
  if (!isBasicCredential(credential)) {
    return `Authentication scheme ${use.name} requires a basic username and password credential`;
  }
  const username = credential.username.normalize('NFC');
  const password = credential.password.normalize('NFC');
  if (containsBasicControl(username) || containsBasicControl(password)) {
    return `Authentication scheme ${use.name} basic credential contains a control character`;
  }
  if (username.includes(':')) {
    return `Authentication scheme ${use.name} basic username contains a colon`;
  }
  return { headers: [['Authorization', `Basic ${utf8Base64(`${username}:${password}`)}`]] };
}

/** A generic `Authorization: <scheme> <credentials>` for an HTTP scheme this client cannot compute. */
export function httpSchemeCredential(
  use: SecurityUse,
  credential: unknown,
): AppliedCredential | string {
  if (!isHttpSchemeCredential(credential)) {
    return `Authentication scheme ${use.name} requires a credentials string`;
  }
  if (use.scheme === undefined) {
    return `Authentication scheme ${use.name} has no declared auth-scheme token`;
  }
  if (containsHeaderControl(use.scheme) || containsHeaderControl(credential.credentials)) {
    return `Authentication scheme ${use.name} contains a control character`;
  }
  return { headers: [['Authorization', `${use.scheme} ${credential.credentials}`]] };
}

/** A header API key, checked against the Headers value contract before Request construction. */
export function headerKeyCredential(
  use: SecurityUse,
  credential: unknown,
): AppliedCredential | string {
  if (typeof credential !== 'string') {
    return `Authentication scheme ${use.name} header API key must be a string`;
  }
  if (containsHeaderControl(credential)) {
    return `Authentication scheme ${use.name} header API key contains a control character`;
  }
  for (let index = 0; index < credential.length; index += 1) {
    if (credential.charCodeAt(index) > 0xff) {
      return `Authentication scheme ${use.name} header API key violates ByteString`;
    }
  }
  if (/^[ \t]|[ \t]$/u.test(credential)) {
    return `Authentication scheme ${use.name} header API key has edge whitespace`;
  }
  if (use.param === undefined) {
    return `Authentication scheme ${use.name} has no declared header name`;
  }
  return { headers: [[use.param, credential]] };
}

/** A query API key, percent-encoded by the ordinary scalar form-style query encoder. */
export function queryKeyCredential(
  use: SecurityUse,
  credential: unknown,
): AppliedCredential | string {
  if (typeof credential !== 'string') {
    return `Authentication scheme ${use.name} query API key must be a string`;
  }
  if (use.param === undefined) {
    return `Authentication scheme ${use.name} has no declared query name`;
  }
  return { query: [[use.param, serializeQueryFormExplode(use.param, credential, false)]] };
}

/** A cookie API key: WHATWG Fetch forbids a `Cookie` request header, so the cookie store supplies it. */
export function cookieKeyCredential(
  use: SecurityUse,
  credential: unknown,
): AppliedCredential | string {
  if (credential !== AmbientCookieCredential) {
    return `Authentication scheme ${use.name} requires the ambient cookie credential`;
  }
  return {};
}

/** Mutual TLS: the certificate is threaded through a custom fetch, so nothing goes on the request. */
export function mutualTlsCredential(
  use: SecurityUse,
  credential: unknown,
): AppliedCredential | string {
  if (credential !== AmbientClientCertificate) {
    return `Authentication scheme ${use.name} requires the ambient client certificate credential`;
  }
  return {};
}

function serializeSelectedAuth(
  url: URL,
  members: readonly SelectedAuthMember[],
): SerializedAuth | string {
  const headers: (readonly [string, string])[] = [];
  const query: string[] = [];
  let occupiedQueryNames: Set<string> | undefined;
  for (const { use, credential } of members) {
    // A hand-built or drifted descriptor must fail closed rather than throw out of `execute` or
    // silently send the request without this member's credential.
    if (typeof use.apply !== 'function') {
      return `Authentication scheme ${use.name} has no credential serializer`;
    }
    const applied = use.apply(use, credential);
    if (typeof applied === 'string') {
      return applied;
    }
    if (applied.headers !== undefined) {
      headers.push(...applied.headers);
    }
    for (const [name, component] of applied.query ?? []) {
      occupiedQueryNames ??= new Set(url.searchParams.keys());
      if (occupiedQueryNames.has(name)) {
        return `Authentication query parameter ${name} is already present`;
      }
      query.push(component);
      occupiedQueryNames.add(name);
    }
  }
  if (query.length !== 0) {
    const prefix = url.search.length === 0 ? '' : `${url.search.slice(1)}&`;
    url.search = `${prefix}${query.join('&')}`;
  }
  return { headers };
}

function isParamPrimitive(value: unknown): value is ParamPrimitive {
  return typeof value === 'string' ||
    typeof value === 'number' ||
    typeof value === 'boolean' ||
    typeof value === 'bigint';
}

function isParamValue(value: unknown): value is ParamValue {
  if (isParamPrimitive(value)) {
    return true;
  }
  if (Array.isArray(value)) {
    return value.every(isParamPrimitive);
  }
  return isRecord(value) && Object.values(value).every(isParamPrimitive);
}

function isNonFiniteNumber(value: ParamPrimitive): boolean {
  return typeof value === 'number' && !Number.isFinite(value);
}

// A value is written as the text `String` gives it, and no receiver reads `NaN` or `Infinity` back as a number, so a value carrying either, itself or as an item or member, is refused rather than sent.
function hasNonFiniteNumber(value: ParamValue): boolean {
  if (isParamPrimitive(value)) {
    return isNonFiniteNumber(value);
  }
  return (Array.isArray(value) ? value : Object.values(value)).some(isNonFiniteNumber);
}

// A part or item codec reports a value it cannot convert as the whole-input codec does, so a body it fails while it is still being encoded is a `request-transform` result.
function encodeFailure(cause: unknown): RequestPhaseFailure {
  if (cause instanceof TransformError) {
    return { outcome: 'request-transform', ok: false, error: cause };
  }
  const message = cause instanceof Error ? cause.message : 'request encoding failed';
  return { outcome: 'request-encode', ok: false, message, cause };
}

function requestMiddlewareFailure(cause: unknown): RequestPhaseFailure {
  return { outcome: 'request-middleware', ok: false, cause };
}

// Branches on the whole object literal, not on a computed `outcome` value: a conditional in the
// discriminant position widens it to `string` and stops the literal from selecting a union member.
function abortedRequest(reason: unknown): RequestPhaseFailure {
  return isTimeoutReason(reason)
    ? { outcome: 'timeout', ok: false, reason }
    : { outcome: 'aborted', ok: false, reason };
}

// A failed `fetch()` is guaranteed to reject with a TypeError, so the real thing passes through by
// identity. `transport.fetch` is an injection seam that can throw anything, so anything else is
// wrapped rather than asserted — establishing the declared type by construction.
function networkFailure(cause: unknown): RequestPhaseFailure {
  return {
    outcome: 'network',
    ok: false,
    cause: cause instanceof TypeError ? cause : new TypeError('fetch failed', { cause }),
  };
}

function absoluteBaseUrl(transport: Transport, descriptor: OperationDescriptor): string {
  if (descriptor.baseUrl.kind === 'server') {
    const server = descriptor.baseUrl.servers[descriptor.baseUrl.index];
    if (server === undefined) {
      throw new TypeError('the configured server index did not resolve');
    }
    let selected = server.url;
    for (const [name, declaredDefault] of server.variables) {
      const value = transport.serverVariables?.[name] ?? declaredDefault;
      selected = selected.replaceAll(`{${name}}`, value);
    }
    if (!URL.canParse(selected)) {
      if (transport.baseUrl === undefined) {
        throw new TypeError('no absolute base URL resolved for the operation');
      }
      return new URL(selected, transport.baseUrl).toString();
    }
    // A configured baseUrl wins and short-circuits: an unresolved `{placeholder}` in the server URL
    // is moot because the server URL is discarded. Only when nothing overrides it does an unresolved
    // variable make the operation URL unusable, so the throw follows the fallback rather than
    // preceding it.
    if (transport.baseUrl !== undefined) {
      return transport.baseUrl;
    }
    if (/\{[^{}]+\}/u.test(selected)) {
      throw new TypeError('a server variable is unresolved');
    }
    return selected;
  }
  let resolved = transport.baseUrl;
  if (resolved === undefined) {
    if (descriptor.baseUrl.kind === 'runtime') {
      throw new TypeError('no absolute base URL resolved for the operation');
    }
    resolved = descriptor.baseUrl.value;
  }
  if (!URL.canParse(resolved)) {
    throw new TypeError('the resolved base URL is not absolute');
  }
  return resolved;
}

function findParamPlan(
  descriptor: OperationDescriptor,
  location: ParamPlan['location'],
  name: string,
): ParamPlan {
  const plan = descriptor.params.find(
    (candidate) => candidate.location === location && candidate.name === name,
  );
  if (plan === undefined) {
    throw new TypeError(`parameter plan ${location}:${name} is missing`);
  }
  return plan;
}

function serializedParam(plan: ParamPlan, input: Readonly<Record<string, unknown>>): string | null {
  const group = input[plan.location];
  const value = isRecord(group) ? group[plan.name] : undefined;
  if (value === undefined) {
    if (plan.required) {
      throw new TypeError(`required parameter ${plan.name} is missing`);
    }
    return null;
  }
  if ('content' in plan) {
    // A content JSON parameter serializes the raw typed value; its serializer owns stringification,
    // so the flat-`ParamValue` guard does not apply.
    return plan.serialize(plan.name, value, plan.allowReserved);
  }
  if (!isParamValue(value)) {
    throw new TypeError(`parameter ${plan.name} has an unsupported value`);
  }
  if (hasNonFiniteNumber(value)) {
    throw new TypeError(`parameter ${plan.name} requires a finite number`);
  }
  return plan.serialize(plan.name, value, plan.allowReserved);
}

// The WHATWG URL parser's own definitions: a single-dot segment is "." or a case-insensitive
// "%2e", and a double-dot segment is any two of those in sequence. The optional leading slash is
// the separator a group carries, matched in place rather than sliced off — this runs per segment
// per request, and the slice existed only to drop one character before an anchored test.
const DOT_SEGMENT = /^\/?(?:\.|%2e){1,2}$/i;

function operationUrl(
  transport: Transport,
  descriptor: OperationDescriptor,
  input: Readonly<Record<string, unknown>>,
): URL {
  let path = '';
  for (const group of descriptor.path) {
    let segment = '';
    for (const part of group) {
      if (part.kind === 'literal') {
        segment += part.text;
      } else {
        const plan = findParamPlan(descriptor, 'path', part.name);
        const value = serializedParam(plan, input);
        if (value === null) {
          throw new TypeError(`path parameter ${part.name} is missing`);
        }
        segment += value;
      }
    }
    // A segment that *is* a dot segment never reaches the wire: RFC 3986 §5.2.4 removes "." and
    // pops the parent for "..", and every WHATWG entry point applies it — the URL constructor, the
    // pathname setter and the Request constructor alike, to the %2e spellings as well as the bare
    // ones. So there is no encoding that survives, and the only choice is between failing here and
    // sending the request to a different URL than the caller asked for. An empty label parameter
    // serializes to "." and an exploded label over two empty members to "..", which is how a
    // caller's own data reaches this.
    //
    // Exact match only. Label output like ".3,4,5" or ".x" is not a dot segment and must stay
    // byte-identical.
    if (DOT_SEGMENT.test(segment)) {
      throw new TypeError(
        `operation ${descriptor.operationId} produced the path segment "${segment}", which a URL removes rather than requests`,
      );
    }
    path += segment;
  }

  const base = absoluteBaseUrl(transport, descriptor);
  const baseWithSlash = base.endsWith('/') ? base : `${base}/`;
  const url = new URL(path.replace(/^\/+/, ''), baseWithSlash);
  const query: string[] = [];
  for (const plan of descriptor.params) {
    if (plan.location !== 'query') {
      continue;
    }
    const fragment = serializedParam(plan, input);
    if (fragment !== null && fragment.length !== 0) {
      query.push(fragment);
    }
  }
  if (query.length !== 0) {
    const prefix = url.search.length === 0 ? '' : `${url.search.slice(1)}&`;
    url.search = `${prefix}${query.join('&')}`;
  }
  // A querystring parameter is the whole query string (OAS 3.2 §4.12.1), and no query parameter can sit beside it. The `?` is written explicitly because the setter strips one leading `?` from the value itself.
  if (descriptor.querystring !== undefined) {
    const value = input['querystring'];
    if (value === undefined) {
      if (descriptor.querystring.required) {
        throw new TypeError('required querystring parameter is missing');
      }
    } else {
      const search = descriptor.querystring.encode(value);
      url.search = search.length === 0 ? '' : `?${search}`;
    }
  }
  return url;
}

/** A form-urlencoded querystring: the fields serialize exactly as a urlencoded body's do. */
export function urlencodedQuerystring(fields: readonly UrlencodedFieldPlan[]): QuerystringEncoder {
  return (value) =>
    encodeFormUrlencodedBody(urlencodedFields(fields, value, 'form-urlencoded querystring'));
}

function querystringJson(value: unknown): string {
  const serialized = JSON.stringify(value);
  if (serialized === undefined) {
    throw new TypeError('querystring value is not JSON-serializable');
  }
  return serialized;
}

/** A JSON querystring: the JSON text, percent-encoded, with no `name=` (OAS 3.2 §4.12.8). */
export const jsonQuerystring: QuerystringEncoder = (value) =>
  encodeComponent(querystringJson(value), false);

function querystringString(value: unknown): string {
  if (typeof value !== 'string') {
    throw new TypeError('querystring value must be a string');
  }
  return value;
}

// RFC 3986 §3.4: a query holds pchar, `/` and `?`, which leaves `#`, `[`, `]`, and a `%` that does not start a percent-encoded triple as the reserved characters it cannot hold. `'` is encoded as well, because the URL setter encodes it in an http(s) query (WHATWG URL, special-query percent-encode set), so what this returns is what is sent.
const QUERY_RESERVED = "!$&()*+,;=:@/?";
const PERCENT_TRIPLE = /%[0-9A-Fa-f]{2}/gu;

/**
 * A text/plain querystring: the caller's string is the query string, kept as written except that every character a URL query cannot hold is percent-encoded. Percent-encoded triples pass through.
 */
export const textQuerystring: QuerystringEncoder = (value) => {
  const text = querystringString(value);
  let encoded = '';
  let start = 0;
  for (const triple of text.matchAll(PERCENT_TRIPLE)) {
    encoded += encodeComponent(text.slice(start, triple.index), QUERY_RESERVED) + triple[0];
    start = triple.index + triple[0].length;
  }
  return encoded + encodeComponent(text.slice(start), QUERY_RESERVED);
};

/** Any other media type: the caller's pre-serialized string, percent-encoded as one component. */
export const serializedQuerystring: QuerystringEncoder = (value) =>
  encodeComponent(querystringString(value), false);

function sameParameters(left: ParsedMediaType, right: ParsedMediaType): boolean {
  if (left.parameters.length !== right.parameters.length) {
    return false;
  }
  return left.parameters.every(
    ([name, value], index) =>
      right.parameters[index]?.[0] === name && right.parameters[index]?.[1] === value,
  );
}

// RFC 9110 §12.5.1 media-range specificity, used to classify a received response Content-Type
// against declared response keys: only the most specific applicable key is chosen. A concrete
// `type/subtype` whose parameters are all present in the received type outranks a bare
// `type/subtype`, which outranks a `type/*` range, which outranks `*/*`; among concrete keys, more
// matched parameters is more specific. This subset rule (declared parameters ⊆ received) is what
// lets a bare `application/json` still match a `application/json; charset=utf-8` response while
// `application/json;stream=watch` selects over it for a watch stream. Requests use exact matching
// instead (`selectedMediaType`): the caller picks the wire media type, so it must equal a declared
// key. Parameter names compare case-insensitively and values byte-for-byte — `parseMediaType`
// already lower-cases names (and the charset value), so the stored pairs compare directly. Returns a
// specificity score (higher = more specific) or -1 when the declared key does not apply.
function mediaSpecificity(declared: ParsedMediaType, actual: ParsedMediaType): number {
  if (declared.type === '*' && declared.subtype === '*') {
    return declared.parameters.length === 0 ? 0 : -1;
  }
  if (declared.subtype === '*') {
    return declared.type === actual.type && declared.parameters.length === 0 ? 1 : -1;
  }
  if (declared.type !== actual.type || declared.subtype !== actual.subtype) {
    return -1;
  }
  for (const [name, value] of declared.parameters) {
    const found = actual.parameters.find(([candidate]) => candidate === name);
    if (found === undefined || found[1] !== value) {
      return -1;
    }
  }
  // A concrete type/subtype outranks every range; a matched parameter makes it more specific still.
  return 2 + declared.parameters.length;
}

// Index of the most specific declared key applicable to `actual`, or -1 when none applies. Equal
// specificity breaks by canonical byte order (declared keys are ASCII canonical media types), so the
// choice is deterministic regardless of the order the keys were declared in.
function mostSpecificMedia(actual: ParsedMediaType, declared: readonly string[]): number {
  let best = -1;
  let bestScore = -1;
  for (const [index, key] of declared.entries()) {
    const parsed = parseMediaType(key);
    if (parsed === null) {
      continue;
    }
    const score = mediaSpecificity(parsed, actual);
    if (score < 0) {
      continue;
    }
    // Only meaningful once a key has been chosen, which a non-negative equal score implies.
    const incumbent = best < 0 ? undefined : declared[best];
    if (
      score > bestScore ||
      (score === bestScore && incumbent !== undefined && key < incumbent)
    ) {
      best = index;
      bestScore = score;
    }
  }
  return best;
}

/** Reads an admitted entry that is already the media string itself. */
const mediaItself = (entry: string): string => entry;

// Returns the matching entry alongside its index. Callers that key a parallel array by position
// take the index; the content-discriminated body takes the entry, which is how it reaches its
// encoder without indexing back into the array the index came from. An entry `callerBoundary`
// marks matches whatever `boundary` the caller names, which the selection carries as `boundary`.
function selectedMediaType<T>(
  input: unknown,
  admitted: readonly T[],
  mediaOf: (entry: T) => string,
  callerBoundary: readonly boolean[] = [],
): {
  readonly declared: string;
  readonly concrete: string;
  readonly index: number;
  readonly entry: T;
  readonly boundary: string | undefined;
  readonly multipartUnderRange: boolean;
} {
  if (typeof input !== 'string') {
    throw new TypeError('a concrete contentType selection is required');
  }
  const actual = parseMediaType(input);
  if (actual === null || actual.type === '*' || actual.subtype === '*') {
    throw new TypeError('contentType must be a well-formed concrete media type');
  }

  for (const tier of ['exact', 'range', 'any'] as const) {
    for (const [index, entry] of admitted.entries()) {
      const declared = mediaOf(entry);
      const parsed = parseMediaType(declared);
      if (parsed === null) {
        continue;
      }
      const exact =
        parsed.type === actual.type &&
        parsed.subtype === actual.subtype &&
        (callerBoundary[index]
          ? sameParameters(withoutBoundary(parsed), withoutBoundary(actual))
          : sameParameters(parsed, actual));
      const range =
        parsed.type === actual.type && parsed.subtype === '*' && parsed.parameters.length === 0;
      const any = parsed.type === '*' && parsed.subtype === '*' && parsed.parameters.length === 0;
      if (
        (tier === 'exact' && exact) ||
        (tier === 'range' && range) ||
        (tier === 'any' && any)
      ) {
        const boundary = actual.parameters.find(([name]) => name === 'boundary')?.[1];
        const multipartUnderRange = tier !== 'exact' && actual.type === 'multipart';
        return {
          declared,
          concrete: serializeMediaType(actual),
          index,
          entry,
          boundary,
          multipartUnderRange,
        };
      }
    }
  }
  throw new TypeError('contentType does not match an admitted media type');
}

function withoutBoundary(parsed: ParsedMediaType): ParsedMediaType {
  return { ...parsed, parameters: parsed.parameters.filter(([name]) => name !== 'boundary') };
}

// The selected media of a part whose caller selects it, refusing a multipart body oasts does not frame, under a concrete media marked `callerBoundary` or a `multipart/*` type matched by a range or `*/*`, when the caller names no boundary for it, since its parts cannot be read without one, or names one RFC 2046 §5.1.1 does not allow, which no receiver has to read.
function selectedPartMedia(
  selected: unknown,
  policy: { readonly admitted: readonly string[]; readonly callerBoundary?: readonly boolean[] },
): { readonly concrete: string; readonly index: number } {
  const chosen = selectedMediaType(selected, policy.admitted, mediaItself, policy.callerBoundary);
  if (
    (policy.callerBoundary?.[chosen.index] === true || chosen.multipartUnderRange) &&
    !validMultipartBoundary(chosen.boundary ?? '')
  ) {
    throw new TypeError('contentType must name a valid boundary of the multipart body it carries');
  }
  return chosen;
}

/** Whether `selected` names a byte media of a part whose media mix text and bytes, matched as the encoder matches it, so a request check skips the upload its schema does not describe; a selection the encoder refuses names none, and the check still runs. */
export function selectsUploadMedia(
  selected: unknown,
  admitted: readonly string[],
  payloads: readonly MultipartValueContent['payload'][],
  callerBoundary: readonly boolean[] = [],
): boolean {
  try {
    return (
      payloads[selectedMediaType(selected, admitted, mediaItself, callerBoundary).index] === 'binary'
    );
  } catch {
    return false;
  }
}

/** How one element of a body encoded by position holds its part's value: under the member a named part of array-modelled form data keys, under the one member a caller names, or as the element itself, then in a wrapper's `body` when `wrapped`. */
export type PositionalPartRead = {
  readonly key?: string;
  readonly caller?: true;
  readonly wrapped: boolean;
};

/** The value of every part a body encoded by position sends, for a check of its schema's array keywords: each element read as `prefix`, then `rest`, says, with the trailing `undefined` elements the encoder does not send left out. A read through an element that is no object yields `undefined`, which the check reports. */
export function positionalPartValues(
  elements: readonly unknown[],
  prefix: readonly PositionalPartRead[],
  rest: PositionalPartRead | null,
): unknown[] {
  let sent = elements.length;
  while (sent > 0 && elements[sent - 1] === undefined) {
    sent -= 1;
  }
  return elements.slice(0, sent).map((element, index) => {
    const read = prefix[index] ?? rest ?? { wrapped: false };
    let value: unknown = element;
    if (read.key !== undefined) {
      value = isRecord(value) ? value[read.key] : undefined;
    } else if (read.caller === true) {
      const members = isRecord(value) ? Object.values(value) : [];
      value = members.length === 1 ? members[0] : undefined;
    }
    if (read.wrapped) {
      value = isRecord(value) ? value['body'] : undefined;
    }
    return value;
  });
}

/** A `application/x-www-form-urlencoded` request body over the declared fields. */
export function urlencodedBody(
  contentType: string,
  fields: readonly UrlencodedFieldPlan[],
): BodyEncoder {
  return (input) => {
    assertBodyPresent(input);
    return Promise.resolve(serializeUrlencoded(contentType, fields, input));
  };
}

function serializeUrlencoded(
  contentType: string,
  plan: readonly UrlencodedFieldPlan[],
  input: unknown,
): SerializedBody {
  return {
    body: encodeFormUrlencodedBody(urlencodedFields(plan, input, 'form-urlencoded body')),
    contentType,
  };
}

function urlencodedFields(
  plan: readonly UrlencodedFieldPlan[],
  input: unknown,
  subject: string,
): UrlencodedField[] {
  if (!isRecord(input)) {
    throw new TypeError(`${subject} must be an object`);
  }
  const fields: UrlencodedField[] = [];
  for (const field of plan) {
    // An own property only, so a field named like an `Object.prototype` member (`constructor`, `toString`) is absent when the caller leaves it out.
    const value = Object.hasOwn(input, field.name) ? input[field.name] : undefined;
    if (value === undefined) {
      if (field.required) {
        throw new TypeError(`required form field ${field.name} is missing`);
      }
      continue;
    }
    if ('payloads' in field) {
      // Content-based field: the OAS 3.1.1 Encoding Object contentType picks a payload kind, which
      // decides between JSON serialization and the form-style text serializer.
      let body: unknown;
      let kind: 'json' | 'text' | undefined;
      if (field.contentType === undefined) {
        body = value;
        kind = field.payloads[0];
      } else {
        const wrapper = urlencodedWrapper(value);
        const selected = selectedMediaType(wrapper.contentType, field.contentType.admitted, mediaItself);
        kind = field.payloads[selected.index];
        body = wrapper.body;
      }
      if (kind === undefined) {
        throw new TypeError(
          `form field ${field.name} has no payload kind for the selected media type`,
        );
      }
      if (kind === 'json') {
        fields.push({ name: field.name, json: body });
      } else {
        if (!isParamValue(body)) {
          throw new TypeError(`form field ${field.name} has an unsupported value`);
        }
        if (hasNonFiniteNumber(body)) {
          throw new TypeError(`form field ${field.name} requires a finite number`);
        }
        // Text delegates to the form-style serializer: byte-identical to plain strings and
        // preserving arrays as repeated pairs.
        fields.push({
          name: field.name,
          value: body,
          style: 'form',
          explode: true,
          allowReserved: false,
        });
      }
      continue;
    }
    if (!isParamValue(value)) {
      throw new TypeError(`form field ${field.name} has an unsupported value`);
    }
    if (hasNonFiniteNumber(value)) {
      throw new TypeError(`form field ${field.name} requires a finite number`);
    }
    // Spread rather than assign: a field that declares no style is not a field whose style is
    // undefined, and exactOptionalPropertyTypes makes a consumer's compiler say so.
    fields.push({
      name: field.name,
      value,
      ...(field.style === undefined ? {} : { style: field.style }),
      ...(field.explode === undefined ? {} : { explode: field.explode }),
      ...(field.allowReserved === undefined ? {} : { allowReserved: field.allowReserved }),
    });
  }
  return fields;
}

function urlencodedWrapper(value: unknown): {
  readonly body: unknown;
  readonly contentType: unknown;
} {
  if (!isRecord(value)) {
    throw new TypeError('urlencoded content wrapper must be an object');
  }
  return { body: value['body'], contentType: value['contentType'] };
}

function multipartWrapper(value: unknown): MultipartWrapper {
  if (!isRecord(value)) {
    throw new TypeError('multipart wrapper must be an object');
  }
  return {
    body: value['body'],
    contentType: value['contentType'],
    filename: value['filename'],
  };
}

// A `File` names itself; a `Blob` or raw bytes are named `blob`, as `FormData` names a `Blob` that is not a `File` (WHATWG XHR, creating an entry), because receivers file a part as an upload only when its Content-Disposition carries a filename (RFC 7578 §4.2).
function blobFilename(value: unknown): string | undefined {
  if (value instanceof Blob) {
    return 'name' in value && typeof value.name === 'string' ? value.name : 'blob';
  }
  return value instanceof Uint8Array ? 'blob' : undefined;
}

async function multipartPayload(kind: MultipartValueContent['payload'], value: unknown): Promise<Uint8Array> {
  if (kind === 'binary') {
    if (value instanceof Uint8Array) {
      return value;
    }
    if (value instanceof Blob) {
      return new Uint8Array(await value.arrayBuffer());
    }
    throw new TypeError('binary multipart fields require Uint8Array, Blob, or File');
  }
  if (kind === 'text') {
    // A text part carries a scalar as the text `String` writes for it; no receiver reads `NaN` or `Infinity` back as a number, so they are refused rather than sent.
    if (typeof value === 'number' && !Number.isFinite(value)) {
      throw new TypeError('text multipart fields require a finite number');
    }
    if (!isParamPrimitive(value)) {
      throw new TypeError('text multipart fields require a string, number, boolean or bigint');
    }
    return UTF8_ENCODER.encode(String(value));
  }
  const json = JSON.stringify(value);
  if (json === undefined) {
    throw new TypeError('JSON multipart field is not serializable');
  }
  return UTF8_ENCODER.encode(json);
}

// A part whose payloads mix JSON and bytes takes an upload only under a byte media. JSON would write a `Blob` as `{}` and a `Uint8Array` as an object of its indices, so under a JSON media of such a part either is refused rather than sent as data it does not carry, whether the part is placed by name or by position. A part whose media all take one payload kind keeps serializing what it is given; the generated plan of a part by name of a top-level body is always such a part, while a plan built by hand that gives a part by name both payloads is refused the same way.
function refuseUploadUnderMixedJson(
  payloads: MultipartValueContent['payloads'],
  payload: MultipartValueContent['payload'],
  body: unknown,
  label: string,
): void {
  if (
    payload === 'json' &&
    payloads?.includes('binary') === true &&
    (body instanceof Blob || body instanceof Uint8Array)
  ) {
    throw new TypeError(`${label} takes an upload only under a byte media type, not under its JSON media type`);
  }
}

// Resolves the part Content-Type and the body payload kind from one media selection so they can
// never disagree. A wrapped part admits caller media selection; the payload kind must follow the
// selected admitted index, not payloads[0] — otherwise a non-first selection stamps the selected
// media on a body serialized with the first kind.
function multipartMedia(
  plan: MultipartFieldPlan & MultipartValueContent,
  selected: unknown,
  body: unknown,
): { readonly contentType: string | undefined; readonly payload: MultipartValueContent['payload'] } {
  if (plan.contentType.kind === 'none') {
    return { contentType: undefined, payload: plan.payload };
  }
  if (plan.contentType.kind === 'by-value') {
    return byValueMedia(plan.contentType, body, `multipart field ${plan.name}`);
  }
  if (!plan.wrapper) {
    if (plan.contentType.kind === 'selected') {
      throw new TypeError('selected multipart media requires a wrapper');
    }
    return { contentType: plan.contentType.value, payload: plan.payload };
  }
  const chosen = selectedPartMedia(
    selected,
    plan.contentType.kind === 'fixed' ? { admitted: [plan.contentType.value] } : plan.contentType,
  );
  // `payloads` is absent only for the fixed single-media wrapper case, which has one payload kind.
  const payload = plan.payloads === undefined ? plan.payload : plan.payloads[chosen.index];
  if (payload === undefined) {
    throw new TypeError(
      `multipart field ${plan.name} has no payload kind for the selected media type`,
    );
  }
  return { contentType: chosen.concrete, payload };
}

// A part sent by its value's media writes an object or array, a non-null one, as JSON under its JSON media and anything else under its text media, where the text payload refuses what has no text form. An upload has neither form, and JSON would write a `Blob` as `{}` and bytes as an object of their indices, so it is refused rather than sent as data it does not carry.
function byValueMedia(
  policy: { readonly text: string; readonly json: string },
  body: unknown,
  label: string,
): { readonly contentType: string; readonly payload: 'json' | 'text' } {
  if (body instanceof Blob || body instanceof ArrayBuffer || ArrayBuffer.isView(body)) {
    throw new TypeError(`${label} takes no upload, since it is sent as text or JSON by its value`);
  }
  return typeof body === 'object' && body !== null
    ? { contentType: policy.json, payload: 'json' }
    : { contentType: policy.text, payload: 'text' };
}

async function multipartPart(plan: MultipartFieldPlan, value: unknown): Promise<MultipartPart> {
  if (value === null) {
    throw new TypeError(`multipart field ${plan.name} cannot be null`);
  }
  const wrapper = plan.wrapper ? multipartWrapper(value) : undefined;
  const body = wrapper === undefined ? value : wrapper.body;
  if (body === null || body === undefined) {
    throw new TypeError(`multipart field ${plan.name} has no body`);
  }
  const rawFilename = wrapper?.filename;
  if (rawFilename !== undefined && typeof rawFilename !== 'string') {
    throw new TypeError(`multipart field ${plan.name} filename must be a string`);
  }
  // Restated as a typed binding rather than reused from the guard above: `!== undefined` narrows
  // nothing when a consumer compiles with `strictNullChecks` off, so the guard's own narrowing is
  // not available to every project this lands in. A `typeof` test is.
  const selectedFilename: string | undefined =
    typeof rawFilename === 'string' ? rawFilename : undefined;
  const content =
    plan.payload === 'multipart'
      ? await nestedMultipartContent(plan, body)
      : await valueMultipartContent(plan.payloads, multipartMedia(plan, wrapper?.contentType, body), body, `multipart field ${plan.name}`, plan.encode);
  const filename = plan.filename ? selectedFilename ?? blobFilename(body) : undefined;
  return {
    name: plan.name,
    payload: content.payload,
    ...(content.contentType === undefined ? {} : { contentType: content.contentType }),
    ...(filename === undefined ? {} : { filename }),
  };
}

// The part's codec runs once its media is chosen, and only on a JSON payload: a value its media sends as text keeps the digits `String` writes for a `bigint`.
async function valueMultipartContent(
  payloads: MultipartValueContent['payloads'],
  media: { readonly contentType: string | undefined; readonly payload: MultipartValueContent['payload'] },
  body: unknown,
  label: string,
  encode: ValueEncoder | undefined,
): Promise<{ readonly payload: Uint8Array; readonly contentType: string | undefined }> {
  refuseUploadUnderMixedJson(payloads, media.payload, body, label);
  const value = media.payload === 'json' && encode !== undefined ? encode(body) : body;
  return { payload: await multipartPayload(media.payload, value), contentType: media.contentType };
}

// The nested body is framed first, so its bytes are the outer part's payload and the outer boundary is chosen over them, its collision check included. A `boundary` the document declares on the nested media type is dropped, and the nested body's own is sent instead.
async function nestedMultipartContent(
  plan: MultipartNestedContent,
  body: unknown,
): Promise<{ readonly payload: Uint8Array; readonly contentType: string }> {
  const parts =
    'prefix' in plan.nested
      ? await positionalMultipartParts(plan.nested, body)
      : await namedMultipartParts(plan.nested, body);
  const encoded = await encodeMultipart(parts, multipartMediaWithoutBoundary(plan.contentType.value));
  return { payload: encoded.body, contentType: encoded.contentTypeHeader };
}

/** A `multipart/form-data` request body over the declared fields, sent under its declared media type unless a content-discriminated body selects one. */
export function multipartBody(
  fields: readonly MultipartFieldPlan[],
  declared?: string,
): BodyEncoder {
  return (input, mediaType) => {
    assertBodyPresent(input);
    return serializeMultipart(fields, input, mediaType ?? declared);
  };
}

// The encoder chooses the boundary, so a `boundary` parameter already on the selected media type is dropped rather than sent beside the encoder's own.
function multipartMediaWithoutBoundary(mediaType: string | undefined): string {
  if (mediaType === undefined) {
    return 'multipart/form-data';
  }
  const parsed = parseMediaType(mediaType);
  if (parsed === null) {
    throw new TypeError('multipart body media type must be well-formed');
  }
  return serializeMediaType({
    ...parsed,
    parameters: parsed.parameters.filter(([name]) => name !== 'boundary'),
  });
}

function boundaryParameter(mediaType: string | null): string | undefined {
  const parsed = mediaType === null ? null : parseMediaType(mediaType);
  return parsed?.parameters.find(([name]) => name === 'boundary')?.[1];
}

async function serializeMultipart(
  plan: readonly MultipartFieldPlan[],
  input: unknown,
  mediaType: string | undefined,
): Promise<SerializedBody> {
  const media = multipartMediaWithoutBoundary(mediaType);
  const encoded = await encodeMultipart(await namedMultipartParts(plan, input));
  return { body: Uint8Array.from(encoded.body), contentType: `${media}; boundary=${encoded.boundary}` };
}

// One part per declared field the caller's object carries, and one per item of a repeated field.
async function namedMultipartParts(
  plan: readonly MultipartFieldPlan[],
  input: unknown,
): Promise<MultipartPart[]> {
  if (!isRecord(input)) {
    throw new TypeError('multipart body must be an object');
  }
  const parts: MultipartPart[] = [];
  for (const field of plan) {
    // An own property only, so a field named like an `Object.prototype` member (`constructor`, `toString`) is absent when the caller leaves it out.
    const value = Object.hasOwn(input, field.name) ? input[field.name] : undefined;
    if (value === undefined) {
      if (field.required) {
        throw new TypeError(`required multipart field ${field.name} is missing`);
      }
      continue;
    }
    if (value === null) {
      throw new TypeError(`multipart field ${field.name} cannot be null`);
    }
    if (field.repeated) {
      if (!Array.isArray(value)) {
        throw new TypeError(`repeated multipart field ${field.name} must be an array`);
      }
      for (const item of value) {
        parts.push(await multipartPart(field, item));
      }
    } else {
      parts.push(await multipartPart(field, value));
    }
  }
  return parts;
}

/** An OpenAPI 3.2 multipart request body encoded by position, sent under its declared media type unless a content-discriminated body selects one. */
export function positionalMultipartBody(
  plan: PositionalMultipartPlan,
  declared: string,
): BodyEncoder {
  return (input, mediaType) => {
    assertBodyPresent(input);
    return serializePositionalMultipart(plan, input, mediaType ?? declared);
  };
}

async function serializePositionalMultipart(
  plan: PositionalMultipartPlan,
  input: unknown,
  mediaType: string,
): Promise<SerializedBody> {
  const media = multipartMediaWithoutBoundary(mediaType);
  const encoded = await encodeMultipart(await positionalMultipartParts(plan, input), media);
  return { body: Uint8Array.from(encoded.body), contentType: encoded.contentTypeHeader };
}

// One part per item of the caller's array, in order, after the count and hole checks.
async function positionalMultipartParts(
  plan: PositionalMultipartPlan,
  input: unknown,
): Promise<MultipartPart[]> {
  if (!Array.isArray(input)) {
    throw new TypeError('positional multipart body must be an array');
  }
  const items: readonly unknown[] = input;
  // Trailing absent parts are not sent. A part's position is its only identity, so an absent part before a present one cannot be skipped.
  let length = items.length;
  while (length > 0 && items[length - 1] === undefined) {
    length -= 1;
  }
  if (length < plan.required) {
    throw new TypeError(
      `positional multipart body has ${length} parts, fewer than the ${plan.required} it requires`,
    );
  }
  // A multipart body carries one or more body parts (RFC 2046 §5.1.1), so a lone close delimiter is no body at all.
  if (length === 0) {
    throw new TypeError("positional multipart body has no parts to send, and a multipart body needs at least one");
  }
  const parts: MultipartPart[] = [];
  for (const [index, slot] of plan.prefix.slice(0, length).entries()) {
    parts.push(await positionalPart(slot, index, items[index], length - 1));
  }
  if (length > plan.prefix.length) {
    if (plan.rest === null) {
      throw new TypeError(
        `positional multipart body takes at most ${plan.prefix.length} parts, got ${length}`,
      );
    }
    for (let index = plan.prefix.length; index < length; index += 1) {
      parts.push(await positionalPart(plan.rest, index, items[index], length - 1));
    }
  }
  return parts;
}

async function positionalPart(
  plan: PositionalPartPlan,
  index: number,
  element: unknown,
  last: number,
): Promise<MultipartPart> {
  if (element === undefined) {
    throw new TypeError(`positional multipart part ${index} is missing but part ${last} is present`);
  }
  return positionalPartOf(plan, `positional multipart part ${index}`, element);
}

// One element as its part, named in a refusal by `label`: the element's index in a body encoded by position, or its place in a stream of parts.
async function positionalPartOf(
  plan: PositionalPartPlan,
  label: string,
  element: unknown,
): Promise<MultipartPart> {
  if (element === null) {
    throw new TypeError(`${label} cannot be null`);
  }
  const { name, value } = positionalPartName(plan.naming, element, label);
  let wrapper: Readonly<Record<string, unknown>> | undefined;
  if (plan.wrapper) {
    if (!isRecord(value)) {
      throw new TypeError(`${label} wrapper must be an object`);
    }
    wrapper = value;
  }
  const body = wrapper === undefined ? value : wrapper['body'];
  if (body === null || body === undefined) {
    throw new TypeError(`${label} has no body`);
  }
  const rawFilename = wrapper?.['filename'];
  if (rawFilename !== undefined && typeof rawFilename !== 'string') {
    throw new TypeError(`${label} filename must be a string`);
  }
  const content =
    plan.payload === 'multipart'
      ? await nestedMultipartContent(plan, body)
      : await valueMultipartContent(plan.payloads, positionalMedia(plan, wrapper?.['contentType'], body, label), body, label, plan.encode);
  const headers = positionalHeaders(plan, wrapper?.['headers'], label);
  const filename =
    plan.filename === true
      ? typeof rawFilename === 'string'
        ? rawFilename
        : blobFilename(body)
      : undefined;
  return {
    ...(name === undefined ? {} : { name }),
    payload: content.payload,
    ...(content.contentType === undefined ? {} : { contentType: content.contentType }),
    ...(filename === undefined ? {} : { filename }),
    ...(headers.length === 0 ? {} : { headers }),
  };
}

// The C0 controls, DEL and the C1 controls (U+0080 to U+009F).
function containsControlCharacter(value: string): boolean {
  for (let index = 0; index < value.length; index += 1) {
    const code = value.charCodeAt(index);
    if (code < 0x20 || (code >= 0x7f && code <= 0x9f)) {
      return true;
    }
  }
  return false;
}

// A part of array-modelled form data is an object with exactly one own enumerable member: its key is the part name, which a named part declares, and its value is what the part carries.
function positionalPartName(
  naming: PositionalPartNaming,
  element: unknown,
  label: string,
): { readonly name: string | undefined; readonly value: unknown } {
  if (naming.kind === 'unnamed') {
    return { name: undefined, value: element };
  }
  if (!isRecord(element)) {
    throw new TypeError(`${label} must be an object with one member, which names the part`);
  }
  const keys = Reflect.ownKeys(element).filter((key) => Object.prototype.propertyIsEnumerable.call(element, key));
  const [key] = keys;
  if (keys.length !== 1) {
    throw new TypeError(
      `${label} must have exactly one member, which names the part; it has ${keys.length}`,
    );
  }
  if (typeof key !== 'string') {
    throw new TypeError(`${label} is keyed by a symbol, which cannot name a part`);
  }
  if (naming.kind === 'named' && key !== naming.name) {
    throw new TypeError(
      `${label} must be named ${JSON.stringify(naming.name)}, not ${JSON.stringify(key)}`,
    );
  }
  // A caller's part name is written into Content-Disposition, so it may hold no control character at all, C1 controls included, which the field-name escaping would write as UTF-8.
  if (naming.kind === 'caller' && containsControlCharacter(key)) {
    // The name is left out of the message, which would otherwise carry the control character itself.
    throw new TypeError(`${label} has a name that contains a control character`);
  }
  return { name: key, value: element[key] };
}

function positionalMedia(
  plan: PositionalPartPlan & MultipartValueContent,
  selected: unknown,
  body: unknown,
  label: string,
): { readonly contentType: string | undefined; readonly payload: MultipartValueContent['payload'] } {
  if (plan.contentType.kind === 'none') {
    return { contentType: undefined, payload: plan.payload };
  }
  if (plan.contentType.kind === 'by-value') {
    return byValueMedia(plan.contentType, body, label);
  }
  if (plan.contentType.kind === 'fixed') {
    return { contentType: plan.contentType.value, payload: plan.payload };
  }
  const chosen = selectedPartMedia(selected, plan.contentType);
  const payload = plan.payloads === undefined ? plan.payload : plan.payloads[chosen.index];
  if (payload === undefined) {
    throw new TypeError(
      `${label} has no payload kind for the selected media type`,
    );
  }
  return { contentType: chosen.concrete, payload };
}

// Only the declared names are read, as own members, and in plan order, so nothing the caller's object carries beyond them reaches the wire.
function positionalHeaders(
  plan: PositionalPartPlan,
  supplied: unknown,
  label: string,
): (readonly [string, string])[] {
  const declared = plan.headers ?? [];
  if (declared.length === 0) {
    return [];
  }
  if (supplied !== undefined && !isRecord(supplied)) {
    throw new TypeError(`${label} headers must be an object`);
  }
  const lines: (readonly [string, string])[] = [];
  for (const header of declared) {
    const value =
      isRecord(supplied) && Object.hasOwn(supplied, header.name) ? supplied[header.name] : undefined;
    if (value === undefined) {
      if (header.required) {
        throw new TypeError(
          `${label} is missing required header ${header.name}`,
        );
      }
      continue;
    }
    if (
      typeof value !== 'string' &&
      typeof value !== 'number' &&
      typeof value !== 'boolean' &&
      typeof value !== 'bigint'
    ) {
      throw new TypeError(
        `${label} header ${header.name} must be a string, number, boolean or bigint`,
      );
    }
    if (typeof value === 'number' && !Number.isFinite(value)) {
      throw new TypeError(`${label} header ${header.name} must be a finite number`);
    }
    lines.push([header.name, String(value)]);
  }
  return lines;
}

/** A JSON request body under the declared media type. */
export function jsonBody(contentType: string): BodyEncoder {
  return (input) => {
    assertBodyPresent(input);
    const body = JSON.stringify(input);
    if (body === undefined) {
      throw new TypeError('JSON body is not serializable');
    }
    return Promise.resolve({ body, contentType });
  };
}

/** A text request body under the declared media type. */
export function textBody(contentType: string): BodyEncoder {
  return (input) => {
    assertBodyPresent(input);
    if (typeof input !== 'string') {
      throw new TypeError('text body must be a string');
    }
    return Promise.resolve({ body: input, contentType });
  };
}

// The bytes are passed to fetch untouched: a streaming body is never validated and never transformed, because both are whole-value operations over a value that does not exist yet at dispatch time, and a per-chunk check would have no branch to report into once the request has been sent.
// A stream that errors mid-flight surfaces as fetch's own rejection.
// This is the raw byte stream of an OpenAPI 3.0/3.1 event stream or a marked streaming media; an OpenAPI 3.2 sequential body is framed from an iterable by `iterableBody` below instead.
/** A streaming request body under the declared media type. */
export function streamBody(contentType: string): BodyEncoder {
  return (input) => {
    assertBodyPresent(input);
    if (!(input instanceof ReadableStream)) {
      throw new TypeError('streaming body must be a ReadableStream');
    }
    return Promise.resolve({ body: input, contentType, duplex: 'half' });
  };
}

// The encoder's declaration lives on a method, so its parameter is compared bivariantly: the body arrives here as any iterable, while an encoder such as `encodeSseEvents` names the item type it frames.
// `item` is the item's codec, which the encoder runs on each item, or on each event's data, before it writes it as JSON.
type SequenceBodyEncoderHost = {
  encode(
    items: AsyncIterable<unknown> | Iterable<unknown>,
    item?: ValueEncoder,
  ): ReadableStream<Uint8Array>;
};

export type SequenceBodyEncoder = SequenceBodyEncoderHost['encode'];

function isItemIterable(value: unknown): value is AsyncIterable<unknown> | Iterable<unknown> {
  // `typeof` excludes a string, which is iterable but is never a sequence of items.
  return (
    typeof value === 'object' &&
    value !== null &&
    // The encoders take the asynchronous iterator whenever the key is present, so the check follows the same choice.
    (Symbol.asyncIterator in value
      ? typeof value[Symbol.asyncIterator] === 'function'
      : Symbol.iterator in value && typeof value[Symbol.iterator] === 'function')
  );
}

const IGNORE_SOURCE_CLOSE_FAILURE = (): void => {};

type ClosableItems = {
  readonly items: AsyncIterable<unknown>;
  readonly close: (reason?: unknown) => Promise<void>;
};

// The caller's items behind an iterator this client can close on its own.
// Once fetch holds the body stream nothing else can cancel it, and fetch can reject without cancelling it, so the source is closed here rather than through the stream.
// Both kinds of iterator are taken now, the synchronous one included, so a source closed before its first item is still told.
function closableItems(input: AsyncIterable<unknown> | Iterable<unknown>): ClosableItems {
  const fromSync = !(Symbol.asyncIterator in input);
  const source: AsyncIterator<unknown> | Iterator<unknown> =
    Symbol.asyncIterator in input ? input[Symbol.asyncIterator]() : input[Symbol.iterator]();
  let open = true;
  // `return` is called before the first `await`, so the source is told during the call that closes it.
  const close = async (reason?: unknown): Promise<void> => {
    if (open) {
      open = false;
      await source.return?.(reason);
    }
  };
  const iterator: AsyncIterator<unknown> = {
    async next() {
      if (!open) {
        return { done: true, value: undefined };
      }
      const step = await source.next();
      // An item that arrives after the close is dropped, since nothing is left to send it to.
      if (!open || step.done === true) {
        open = false;
        return { done: true, value: undefined };
      }
      if (!fromSync) {
        return step;
      }
      // A synchronous source is read the way `for await` reads one: each value is awaited, and a value that rejects closes the source.
      try {
        return { done: false, value: await step.value };
      } catch (cause) {
        await close().catch(IGNORE_SOURCE_CLOSE_FAILURE);
        throw cause;
      }
    },
    async return(reason?: unknown) {
      await close(reason);
      return { done: true, value: undefined };
    },
  };
  return { items: { [Symbol.asyncIterator]: () => iterator }, close };
}

// Each item is taken and framed only as the stream is read, which is normally fetch sending it, so like `streamBody` no per-item validation runs here, and the only per-item transform is the `item` codec the encoder runs on an item an int64 reaches.
// A framing or codec failure therefore errors the body fetch is reading, and surfaces as fetch's own rejection, which the result reports as a network failure.
// A call that ends before fetch resolves closes the caller's source through `release`, so a generator's own cleanup runs.
// A `ReadableStream` is taken as bytes the caller already framed, which is checked first because a stream is itself async-iterable, and it stays the caller's to cancel.
/** A sequential request body (JSON Lines, JSON text sequence or event stream) under the declared media type. */
export function iterableBody(
  contentType: string,
  encode: SequenceBodyEncoder,
  item?: ValueEncoder,
): BodyEncoder {
  return (input) => {
    assertBodyPresent(input);
    if (input instanceof ReadableStream) {
      return Promise.resolve({ body: input, contentType, duplex: 'half' });
    }
    if (!isItemIterable(input)) {
      throw new TypeError('sequential body must be an iterable of items or a ReadableStream');
    }
    const source = closableItems(input);
    return Promise.resolve({
      body: encode(source.items, item),
      contentType,
      duplex: 'half',
      release: (): void => {
        void source.close().catch(IGNORE_SOURCE_CLOSE_FAILURE);
      },
    });
  };
}

/** Frames a stream of parts under the given boundary; `encodeMultipartStream` is the one the operation module passes. */
export type MultipartStreamEncoder = (
  parts: AsyncIterable<MultipartPart>,
  boundary: string,
) => ReadableStream<Uint8Array>;

// The caller's items, each read as its part when the encoder asks for it.
// Closing this iterator closes the caller's source at once, even while an item is still awaited, and a part the plan refuses closes the source before the refusal errors the body.
function streamedParts(plan: PositionalPartPlan, source: ClosableItems): AsyncIterable<MultipartPart> {
  const items = source.items[Symbol.asyncIterator]();
  let index = 0;
  const iterator: AsyncIterator<MultipartPart> = {
    async next() {
      const step = await items.next();
      if (step.done === true) {
        return { done: true, value: undefined };
      }
      const position = index;
      index += 1;
      try {
        return { done: false, value: await positionalPartOf(plan, `multipart stream part ${position}`, step.value) };
      } catch (cause) {
        await source.close(cause).catch(IGNORE_SOURCE_CLOSE_FAILURE);
        throw cause;
      }
    },
    async return(reason?: unknown) {
      await source.close(reason);
      return { done: true, value: undefined };
    },
  };
  return { [Symbol.asyncIterator]: () => iterator };
}

// 128 random bits, so a part's chance of carrying the boundary by accident is negligible; the encoder still checks every part, since a part cannot be framed again once it is sent.
function randomMultipartBoundary(): string {
  let hex = '';
  for (const byte of crypto.getRandomValues(new Uint8Array(16))) {
    hex += byte.toString(16).padStart(2, '0');
  }
  return `oxb-${hex}`;
}

// A `ReadableStream` of parts, read through its reader rather than its async iterator, which not every browser ships.
// Each `next` reads one chunk as one part, closing the source cancels the stream with the reason, and a stream that errors fails the `next` that reads it.
function readableStreamParts(stream: ReadableStream<unknown>): AsyncIterable<unknown> {
  return {
    [Symbol.asyncIterator]: () => {
      const reader = stream.getReader();
      return {
        async next() {
          const step = await reader.read();
          return step.done ? { done: true, value: undefined } : { done: false, value: step.value };
        },
        async return(reason?: unknown) {
          // Not awaited: the stream may be one branch of a tee the caller made, whose cancel settles only once the other branch is cancelled too, so awaiting it would hold up the cancel or refusal that closes the source.
          void reader.cancel(reason).catch(IGNORE_SOURCE_CLOSE_FAILURE);
          return { done: true, value: undefined };
        },
      };
    },
  };
}

// The caller's parts: an iterable as it is, or a `ReadableStream` read one chunk per part, since its chunks are parts this encoder frames rather than bytes the caller framed.
function multipartStreamSource(input: unknown): AsyncIterable<unknown> | Iterable<unknown> {
  if (input instanceof ReadableStream) {
    return readableStreamParts(input);
  }
  if (!isItemIterable(input)) {
    throw new TypeError('multipart stream body must be an iterable of parts');
  }
  return input;
}

// Like `iterableBody`, each part is taken, read and framed only as fetch reads the body, so a failing part errors the body and surfaces as fetch's own rejection, and `release` closes the caller's source for a call that ends before fetch resolves.
/** An OpenAPI 3.2 multipart request body streamed by `itemSchema`: one part per item of the caller's iterable, sent under its declared media type unless a content-discriminated body selects one. */
export function multipartStreamBody(
  mediaType: string,
  plan: PositionalPartPlan,
  encode: MultipartStreamEncoder,
): BodyEncoder {
  return (input, selected) => {
    assertBodyPresent(input);
    const parts = multipartStreamSource(input);
    const media = multipartMediaWithoutBoundary(selected ?? mediaType);
    const boundary = randomMultipartBoundary();
    const source = closableItems(parts);
    return Promise.resolve({
      body: encode(streamedParts(plan, source), boundary),
      contentType: `${media}; boundary=${boundary}`,
      duplex: 'half',
      release: (): void => {
        void source.close().catch(IGNORE_SOURCE_CLOSE_FAILURE);
      },
    });
  };
}

/** A binary request body under the declared media type. */
export function binaryBody(contentType: string): BodyEncoder {
  return (input) => {
    assertBodyPresent(input);
    if (!(input instanceof Uint8Array)) {
      throw new TypeError('binary body must be a Uint8Array');
    }
    return Promise.resolve({ body: Uint8Array.from(input), contentType });
  };
}

// The caller picks the wire media type, so the arm encoders are the union of body kinds this one
// operation declares — an arm the document never names is still never linked.
/** A request body whose media type the caller selects from the declared arms. */
export function discriminatedBody(
  arms: readonly (readonly [string, BodyEncoder])[],
): BodyEncoder {
  return async (input) => {
    assertBodyPresent(input);
    if (!isRecord(input)) {
      throw new TypeError('content-discriminated body requires a wrapper');
    }
    const selected = selectedMediaType(input['contentType'], arms, ([contentType]) => contentType);
    const encoded = await selected.entry[1](input['body'], selected.concrete);
    // The selected concrete type replaces the arm's declared one, but everything else the arm
    // decided about the body — `duplex` and `release` for a streaming arm — has to survive the swap.
    // A multipart arm frames its own bytes, so it built its Content-Type from the selected type plus a boundary the selected type does not carry, and that one stands.
    // An arm sending the caller's bytes under the caller's own boundary sends the selected type, as every other arm does, refusing a multipart boundary RFC 2046 §5.1.1 does not allow, which no receiver has to read; a selected type with no boundary is sent as it is, as a byte body of one media type is.
    const named = boundaryParameter(selected.concrete);
    const boundary = boundaryParameter(encoded.contentType);
    if (boundary !== undefined && boundary !== named) {
      return encoded;
    }
    if (named !== undefined && selected.concrete.startsWith('multipart/') && !validMultipartBoundary(named)) {
      throw new TypeError('contentType must name a valid boundary of the multipart body it carries');
    }
    return { ...encoded, contentType: selected.concrete };
  };
}

function headersFromPairs(pairs: readonly (readonly [string, string])[]): Headers {
  const headers = new Headers();
  for (const [name, value] of pairs) {
    headers.append(name, value);
  }
  return headers;
}

function declarativeHeaders(
  transport: Transport,
  descriptor: OperationDescriptor,
  options: CallOptions | undefined,
): { readonly defaults: Headers; readonly call: Headers } {
  const defaults = headersFromPairs(transport.headers);
  const call = new Headers(options?.headers);
  const credentialHeaders = new Set(descriptor.credentialHeaders.map((name) => name.toLowerCase()));
  for (const headers of [defaults, call]) {
    for (const [name] of headers) {
      if (
        name === 'content-type' ||
        (descriptor.accept !== null && name === 'accept') ||
        credentialHeaders.has(name)
      ) {
        throw new TypeError(`header ${name} is operation-owned`);
      }
    }
  }
  return { defaults, call };
}

function isForbiddenHeader(headers: Headers): boolean {
  for (const [rawName, rawValue] of headers) {
    const name = rawName.toLowerCase();
    if (
      FORBIDDEN_HEADER_NAMES.has(name) ||
      name.startsWith('proxy-') ||
      name.startsWith('sec-')
    ) {
      return true;
    }
    if (METHOD_OVERRIDE_HEADERS.has(name)) {
      for (const value of rawValue.split(',')) {
        if (FORBIDDEN_OVERRIDE_VALUES.has(value.trim().toLowerCase())) {
          return true;
        }
      }
    }
  }
  return false;
}

function assertAllowedHeaders(headers: Headers, message: string): void {
  if (isForbiddenHeader(headers)) {
    throw new TypeError(message);
  }
}

function mergedHeaders(
  transport: Transport,
  descriptor: OperationDescriptor,
  input: Readonly<Record<string, unknown>>,
  options: CallOptions | undefined,
  bodyContentType: string | null,
  authHeaders: readonly (readonly [string, string])[],
): Headers {
  const layers = declarativeHeaders(transport, descriptor, options);
  const headers = new Headers(layers.defaults);
  for (const [name, value] of layers.call) {
    headers.set(name, value);
  }
  for (const plan of descriptor.params) {
    if (plan.location !== 'header') {
      continue;
    }
    const value = serializedParam(plan, input);
    if (value !== null) {
      headers.set(plan.name, value);
    }
  }
  if (bodyContentType !== null) {
    headers.set('Content-Type', bodyContentType);
  }
  if (descriptor.accept !== null) {
    headers.set('Accept', descriptor.accept);
  }
  for (const [name, value] of authHeaders) {
    headers.set(name, value);
  }
  assertAllowedHeaders(headers, 'a generated request header is forbidden');
  return headers;
}

function fetchOptions(
  transport: Transport,
  descriptor: OperationDescriptor,
  options: CallOptions | undefined,
): {
  readonly standard: Readonly<Record<string, unknown>>;
  readonly sidecar: Readonly<Record<string, unknown>>;
} {
  const merged: Record<string, unknown> = { ...descriptor.fetchDefaults };
  if (transport.credentials !== undefined) {
    merged['credentials'] = transport.credentials;
  }
  Object.assign(merged, options?.fetchOptions);

  const standard: Record<string, unknown> = {};
  const extensions: Record<string, unknown> = {};
  for (const [name, value] of Object.entries(merged)) {
    if (STANDARD_FETCH_OPTIONS.has(name)) {
      standard[name] = value;
    } else {
      extensions[name] = value;
    }
  }
  return {
    standard: Object.freeze(standard),
    sidecar: Object.freeze(extensions),
  };
}

function responseMeta(provenanceUrl: string, response: Response): ResponseMeta {
  return {
    url: provenanceUrl,
    status: response.status,
    headers: new Headers(response.headers),
  };
}

// The three fields every response-phase failure carries: which declared branch was selected (null
// when none was), the wire status, and the metadata snapshot. Spread into each tagged constructor
// so a new failure tag cannot silently omit one.
type ResponseFailureBase = {
  readonly match: number | ResponseRangeKey | null;
  readonly status: number;
  readonly meta: ResponseMeta;
};

function responseFailureBase(
  provenanceUrl: string,
  response: Response,
  match: number | ResponseRangeKey | null,
): ResponseFailureBase {
  return { match, status: response.status, meta: responseMeta(provenanceUrl, response) };
}

function responseMiddlewareFailure(
  provenanceUrl: string,
  response: Response,
  cause: unknown,
): ExecutionResult {
  // No branch was selected yet — middleware runs before status matching — so `match` is null.
  return { outcome: 'response-middleware', ok: false, ...responseFailureBase(provenanceUrl, response, null), cause };
}

// Branches on the whole object literal for the same reason `abortedRequest` does: a conditional in
// the discriminant position widens `outcome` to `string`.
function responseAbortFailure(
  provenanceUrl: string,
  response: Response,
  match: number | ResponseRangeKey | null,
  reason: unknown,
): ExecutionResult {
  const base = responseFailureBase(provenanceUrl, response, match);
  return isTimeoutReason(reason)
    ? { outcome: 'response-timeout', ok: false, ...base, reason }
    : { outcome: 'response-aborted', ok: false, ...base, reason };
}

function matchedResponsePlan(
  descriptor: OperationDescriptor,
  status: number,
): ResponsePlan | null {
  const exact = descriptor.responses.find(
    (plan) => plan.kind === 'exact' && plan.status === status,
  );
  if (exact !== undefined) {
    return exact;
  }
  const statusClass = String(Math.floor(status / 100));
  const range = descriptor.responses.find(
    (plan) =>
      plan.kind === 'range' &&
      plan.match.length === 3 &&
      plan.match[0] === statusClass &&
      plan.match.slice(1).toLowerCase() === 'xx',
  );
  if (range !== undefined) {
    return range;
  }
  return descriptor.responses.find((plan) => plan.kind === 'default') ?? null;
}

// The selected entry plus the parsed received media type, which the multipart branch needs for its
// `boundary` parameter — the boundary is never declared, it only ever arrives on the wire.
type SelectedResponseMedia = {
  readonly entry: readonly [string, ResponseMediaDecoder];
  readonly actual: ParsedMediaType;
};

function selectedResponseMedia(
  rawContentType: string | null,
  media: ResponsePlan['media'],
): SelectedResponseMedia | null {
  if (rawContentType === null) {
    return null;
  }
  const actual = parseMediaType(rawContentType);
  if (actual === null || actual.type === '*' || actual.subtype === '*') {
    return null;
  }
  const index = mostSpecificMedia(
    actual,
    media.map((entry) => entry[0]),
  );
  const entry = index < 0 ? undefined : media[index];
  return entry === undefined ? null : { entry, actual };
}

async function decodedBody(
  bytes: ArrayBuffer,
  decoder: 'json' | 'text' | 'binary' | LosslessJsonResponseDecoder,
): Promise<unknown> {
  if (decoder === 'json') {
    return new Response(bytes).json();
  }
  if (typeof decoder !== 'string') {
    const text = await new Response(bytes).text();
    const value: unknown = JSON.parse(text);
    return decoder.lossless === null
      ? value
      : decoder.revive(value, JSON.parse(text, decoder.lossless));
  }
  if (decoder === 'text') {
    return new Response(bytes).text();
  }
  return bytes;
}


function isJsonMediaType(parsed: ParsedMediaType): boolean {
  return parsed.type === 'application' &&
    (parsed.subtype === 'json' || parsed.subtype.endsWith('+json'));
}

function isTextMediaType(parsed: ParsedMediaType): boolean {
  return parsed.type === 'text' ||
    (parsed.type === 'application' && parsed.subtype === 'x-www-form-urlencoded');
}

async function unknownHttpError(
  bytes: ArrayBuffer,
  rawContentType: string | null,
): Promise<UnknownHttpError> {
  if (bytes.byteLength === 0) {
    return { kind: 'empty', contentType: rawContentType, body: undefined };
  }
  const parsed = rawContentType === null ? null : parseMediaType(rawContentType);
  if (rawContentType !== null && parsed !== null && isJsonMediaType(parsed)) {
    return {
      kind: 'json',
      contentType: rawContentType,
      body: await decodedBody(bytes, 'json'),
    };
  }
  if (rawContentType !== null && parsed !== null && isTextMediaType(parsed)) {
    return {
      kind: 'text',
      contentType: rawContentType,
      body: await new Response(bytes).text(),
    };
  }
  return { kind: 'binary', contentType: rawContentType, body: bytes };
}

function matchedResponseResult(
  plan: ResponsePlan,
  status: number,
  payload: unknown,
  selectedContentType: string | null,
  meta: ResponseMeta,
): ExecutionResult {
  const outcome = responseOutcome(plan);
  const ok = status >= 200 && status <= 299;
  if (ok) {
    if (plan.hasContentTypeDiscriminant && selectedContentType !== null) {
      return { outcome, ok: true, status, data: payload, contentType: selectedContentType, meta };
    }
    return { outcome, ok: true, status, data: payload, meta };
  }
  if (plan.hasContentTypeDiscriminant && selectedContentType !== null) {
    return { outcome, ok: false, status, error: payload, contentType: selectedContentType, meta };
  }
  return { outcome, ok: false, status, error: payload, meta };
}

function decodeFailure(
  provenanceUrl: string,
  response: Response,
  match: number | ResponseRangeKey | null,
  message: string,
  cause?: unknown,
): ExecutionResult {
  const base = responseFailureBase(provenanceUrl, response, match);
  return cause === undefined
    ? { outcome: 'response-decode', ok: false, ...base, message }
    : { outcome: 'response-decode', ok: false, ...base, message, cause };
}

async function responseBytes(
  provenanceUrl: string,
  response: Response,
  match: number | ResponseRangeKey | null,
  signal: AbortSignal,
): Promise<ArrayBuffer | ExecutionResult> {
  if (response.body === null) {
    return new ArrayBuffer(0);
  }
  try {
    return await response.arrayBuffer();
  } catch (cause) {
    if (signal.aborted) {
      return responseAbortFailure(provenanceUrl, response, match, signal.reason);
    }
    return decodeFailure(provenanceUrl, response, match, 'response body read failed', cause);
  }
}

// Bytes made in another realm (a `vm` context, an iframe, a polyfilled `fetch`) fail `instanceof Uint8Array`, while `ArrayBuffer.isView` and the built-in tag read internal slots that hold across realms.
function isByteChunk(value: unknown): value is Uint8Array {
  return ArrayBuffer.isView(value) && Object.prototype.toString.call(value) === "[object Uint8Array]";
}

// Reads only as far as the first byte: a branch that declares no payload fails on any byte, so the rest of the body is never needed, and an endless one would otherwise never end the read.
// A body that ends with no bytes, or no body at all, reports `false`; a read failure maps as `responseBytes` maps it.
async function bodyHasBytes(
  provenanceUrl: string,
  response: Response,
  match: number | ResponseRangeKey | null,
  signal: AbortSignal,
): Promise<boolean | ExecutionResult> {
  if (response.body === null) {
    return false;
  }
  try {
    const reader = response.body.getReader();
    for (;;) {
      const chunk = await reader.read();
      if (chunk.done) {
        return false;
      }
      // A custom fetch or middleware can build a body over chunks that are not bytes, which `arrayBuffer()` rejects; reading on past one would never see a byte.
      if (!isByteChunk(chunk.value)) {
        void reader.cancel().catch(IGNORE_BODY_CANCEL_FAILURE);
        throw new TypeError('response body chunk is not a Uint8Array');
      }
      if (chunk.value.byteLength > 0) {
        void reader.cancel().catch(IGNORE_BODY_CANCEL_FAILURE);
        return true;
      }
    }
  } catch (cause) {
    if (signal.aborted) {
      return responseAbortFailure(provenanceUrl, response, match, signal.reason);
    }
    return decodeFailure(provenanceUrl, response, match, 'response body read failed', cause);
  }
}

async function assembleResponse(
  provenanceUrl: string,
  response: Response,
  plan: ResponsePlan | null,
  signal: AbortSignal,
): Promise<ExecutionResult> {
  const match = plan === null ? null : responseOutcome(plan);
  const rawContentType = response.headers.get('Content-Type');
  if (plan === null) {
    const read = await responseBytes(provenanceUrl, response, match, signal);
    if (!(read instanceof ArrayBuffer)) {
      return read;
    }
    try {
      const error = await unknownHttpError(read, rawContentType);
      return {
        outcome: 'unmatched',
        ok: false,
        status: response.status,
        error,
        meta: responseMeta(provenanceUrl, response),
      };
    } catch (cause) {
      return decodeFailure(
        provenanceUrl,
        response,
        null,
        'unmatched response body decoding failed',
        cause,
      );
    }
  }

  if (plan.bodyless || plan.media.length === 0) {
    const hasBytes = await bodyHasBytes(provenanceUrl, response, match, signal);
    if (typeof hasBytes !== 'boolean') {
      return hasBytes;
    }
    if (hasBytes) {
      return decodeFailure(
        provenanceUrl,
        response,
        match,
        plan.bodyless
          ? `bodyless response branch ${plan.match} received body bytes`
          : `no-payload response branch ${plan.match} received body bytes`,
      );
    }
    return matchedResponseResult(
      plan,
      response.status,
      undefined,
      null,
      responseMeta(provenanceUrl, response),
    );
  }

  if (response.status === 204 || response.status === 205 || response.status === 304) {
    return decodeFailure(
      provenanceUrl,
      response,
      match,
      `bodyless status ${String(response.status)} cannot satisfy declared content for ${plan.match}`,
    );
  }
  // Media selection happens before a single body byte is read.
  // A streaming branch has to resolve at the response headers and hand the caller a body nothing has drained.
  // A Content-Type that selects nothing fails at once, so its body is cancelled unread rather than drained, and a read failure or an abort that draining would have met is never reached; so does a buffered multipart body whose boundary RFC 2046 does not allow, below.
  const selected = selectedResponseMedia(rawContentType, plan.media);
  if (selected === null) {
    void response.body?.cancel().catch(IGNORE_BODY_CANCEL_FAILURE);
    return decodeFailure(
      provenanceUrl,
      response,
      match,
      rawContentType === null
        ? 'response Content-Type is missing for a declared payload'
        : `response Content-Type ${rawContentType} does not match declared content`,
    );
  }
  const media = selected.entry[0];
  const decoder = selected.entry[1];
  if (isStreamingResponseDecoder(decoder)) {
    if (response.body === null) {
      // A declared stream that carries no body at all is the same contract violation as a declared payload with no bytes.
      return decodeFailure(
        provenanceUrl,
        response,
        match,
        `streaming response branch ${plan.match} received no body`,
      );
    }
    if ('multipartStream' in decoder) {
      let parts: AsyncIterable<unknown>;
      try {
        parts = decoder.multipartStream(
          response.body,
          signal,
          selected.actual.parameters,
          decoder.plan,
          decoder.onItem,
          decoder.lossless,
        );
      } catch (cause) {
        // The boundary is checked before any byte is read, with the buffered decoder's rule, so both paths refuse the same responses; the unread body is released rather than left open.
        void response.body.cancel().catch(IGNORE_BODY_CANCEL_FAILURE);
        return decodeFailure(
          provenanceUrl,
          response,
          match,
          `response body decoding failed for ${media}`,
          cause,
        );
      }
      return matchedResponseResult(
        plan,
        response.status,
        parts,
        media,
        responseMeta(provenanceUrl, response),
      );
    }
    return matchedResponseResult(
      plan,
      response.status,
      'sse' in decoder
        ? decoder.sse(
            response.body,
            signal,
            decoder.onEvent,
            decoder.data ?? 'json',
            decoder.onFrame ?? null,
            decoder.lossless,
          )
        : 'sequence' in decoder
          ? decoder.sequence(
              response.body,
              signal,
              decoder.framing,
              decoder.onItem,
              null,
              decoder.lossless,
            )
          : decoder.raw(response.body, signal),
      media,
      responseMeta(provenanceUrl, response),
    );
  }

  let unread: ArrayBuffer | undefined;
  const multipart = typeof decoder !== 'string' && !('revive' in decoder);
  if (
    multipart &&
    !validMultipartBoundary(selected.actual.parameters.find(([name]) => name === 'boundary')?.[1] ?? '')
  ) {
    // A multipart body under a boundary RFC 2046 does not allow is refused unread, as a streamed one is, and released. The decoder checks the boundary before it looks at a byte, so decoding no bytes below throws what it throws for the whole body.
    void response.body?.cancel().catch(IGNORE_BODY_CANCEL_FAILURE);
    unread = new ArrayBuffer(0);
  }
  const read = unread ?? (await responseBytes(provenanceUrl, response, match, signal));
  if (!(read instanceof ArrayBuffer)) {
    return read;
  }
  try {
    // The multipart decoder is reached only through the descriptor, so a client with no multipart
    // response never links it. It takes the received media parameters because the boundary lives
    // there and nowhere else.
    const payload = typeof decoder === 'string' || 'revive' in decoder
      ? await decodedBody(read, decoder)
      : 'decodeParts' in decoder
        ? decoder.decodeParts(new Uint8Array(read), selected.actual.parameters, decoder.plan, decoder.lossless)
        : decoder.decode(new Uint8Array(read), selected.actual.parameters, decoder.plan, decoder.lossless);
    return matchedResponseResult(
      plan,
      response.status,
      payload,
      media,
      responseMeta(provenanceUrl, response),
    );
  } catch (cause) {
    // A multipart part's hook that cannot convert its value reports the failure a JSON body's codec reports.
    if (multipart && cause instanceof TransformError) {
      return {
        outcome: 'response-transform',
        ok: false,
        ...responseFailureBase(provenanceUrl, response, match),
        error: cause,
      };
    }
    return decodeFailure(
      provenanceUrl,
      response,
      match,
      `response body decoding failed for ${media}`,
      cause,
    );
  }
}

// Cookie parameters (OAS 3.1 §4.8, `in: cookie`) are operation-owned: each serializes to one
// `name=value` cookie-pair (RFC 6265 §4.1.1) and they join, in declared order, into a single Cookie
// header. They are assembled outside `mergedHeaders` — the caller-header validation path that
// forbids a caller/middleware-injected Cookie — so the operation's own Cookie stays exempt while a
// caller's stays rejected. `serialized` is the wire pair; `name` is the declared parameter name,
// surfaced in the unsendable failure.
type CookieParam = { readonly name: string; readonly serialized: string };

function operationCookieParams(
  descriptor: OperationDescriptor,
  input: Readonly<Record<string, unknown>>,
): readonly CookieParam[] {
  const cookies: CookieParam[] = [];
  // A form or content cookie is sent under its percent-encoded name, a `style: cookie` one under its name as written, so both spellings name a parameter's cookie.
  const declared = descriptor.params.flatMap((plan) =>
    plan.location === 'cookie' ? [plan.name, encodeComponent(plan.name, false)] : [],
  );
  const credentials = descriptor.credentialCookies ?? [];
  const written = new Set<string>();
  for (const plan of descriptor.params) {
    if (plan.location !== 'cookie') {
      continue;
    }
    const serialized = serializedParam(plan, input);
    // An empty exploded `style: cookie` array serializes to no pair at all.
    if (serialized === null || serialized.length === 0) {
      continue;
    }
    // An exploded `style: cookie` object names a pair after each of its keys, so a key must not take over a cookie another parameter or a cookie API key owns, or one another parameter already wrote. A pair under the parameter's own name is its own, and generation already refuses a parameter named like a cookie API key.
    const own = [plan.name, encodeComponent(plan.name, false)];
    for (const pair of serialized.split('; ')) {
      const name = pair.slice(0, pair.indexOf('='));
      if (own.includes(name)) {
        continue;
      }
      if (credentials.includes(name) || declared.includes(name) || written.has(name)) {
        throw new EncodeError(`cookie parameter ${plan.name} would send cookie ${name}, which it does not own`);
      }
      written.add(name);
    }
    cookies.push({ name: plan.name, serialized });
  }
  return cookies;
}

type CookieJar = { cookie: string };

function isCookieJar(value: unknown): value is CookieJar {
  return (
    typeof value === 'object' &&
    value !== null &&
    'cookie' in value &&
    typeof value.cookie === 'string'
  );
}

function readOrigin(value: unknown): string | null {
  if (
    typeof value === 'object' &&
    value !== null &&
    'origin' in value &&
    typeof value.origin === 'string'
  ) {
    return value.origin;
  }
  return null;
}

// Reflect.get returns `any`; the `unknown` return type contains it so no `any` escapes into the
// guards. `document`/`location` are absent from the Node lib typings, so they are read this way.
function ambientGlobal(key: string): unknown {
  return Reflect.get(globalThis, key);
}

function sameOriginCookieJar(requestUrl: string): CookieJar | null {
  const documentValue = ambientGlobal('document');
  if (!isCookieJar(documentValue)) {
    return null;
  }
  const origin = readOrigin(ambientGlobal('location'));
  if (origin === null || origin !== new URL(requestUrl).origin) {
    return null;
  }
  return documentValue;
}

function readCookieValue(jarText: string, name: string): string | null {
  const prefix = `${name}=`;
  for (const entry of jarText.split('; ')) {
    if (entry.startsWith(prefix)) {
      return entry.slice(prefix.length);
    }
  }
  return null;
}

// Writes each cookie-pair into the document jar and reads it back; a browser silently rejects a cookie it will not store (e.g. a disallowed name), so the round-trip is the only proof it took. A `style: cookie` fragment holds several `; `-joined pairs. A jar keeps one value per name, so a request repeating a name (an exploded array) cannot be delivered this way and is refused before anything is written. Each write is read back at once, so nothing follows a rejected pair, and every pair is read back again at the end, so a later write that displaced an earlier pair fails.
function writeVerifiedCookies(jar: CookieJar, cookies: readonly CookieParam[]): boolean {
  const pairs = cookies.flatMap((cookie) =>
    cookie.serialized.split('; ').map((pair) => {
      const separator = pair.indexOf('=');
      return { pair, name: pair.slice(0, separator), value: pair.slice(separator + 1) };
    }),
  );
  if (new Set(pairs.map((entry) => entry.name)).size !== pairs.length) {
    return false;
  }
  for (const { pair, name, value } of pairs) {
    // Explicit `path=/` scopes the cookie to the whole origin. A bare `name=value` inherits the
    // document's default path (RFC 6265 §5.1.4), which can exclude the API route even though the
    // read-back below — resolved against the document URL — still verifies.
    jar.cookie = `${pair}; path=/`;
    if (readCookieValue(jar.cookie, name) !== value) {
      return false;
    }
  }
  const jarText = jar.cookie;
  return pairs.every(({ name, value }) => readCookieValue(jarText, name) === value);
}

type CookieRequestPlan =
  | { readonly kind: 'request'; readonly request: Request }
  | {
      readonly kind: 'failure';
      readonly result: RequestPhaseFailure;
    };

function cookieUnsendableResult(names: readonly string[]): RequestPhaseFailure {
  return { outcome: 'cookie-params-unsendable', ok: false, names };
}

// Layered cookie-delivery guard. It never dispatches and never sniffs the user agent: it builds the
// actual Request, inspects it, and returns the request to send or a failure. Layer 1 — Node/undici
// keeps the Cookie header, so send the probe. Layer 2 — a browser strips
// it (WHATWG Fetch forbidden request-header), so a same-origin document jar carries the cookies, but
// only when the request's credentials mode lets the browser attach them: `omit` attaches nothing,
// so a jar read-back would falsely verify a cookie the browser will silently drop. Layer 3 — neither
// path can deliver the declared cookies, so fail loudly rather than drop API surface.
function prepareCookieRequest(request: Request, cookies: readonly CookieParam[]): CookieRequestPlan {
  const headers = new Headers(request.headers);
  headers.set('cookie', cookies.map((cookie) => cookie.serialized).join('; '));
  const probe = new Request(request, { headers });
  if (probe.headers.get('cookie') !== null) {
    return { kind: 'request', request: probe };
  }
  const jar = sameOriginCookieJar(request.url);
  if (jar !== null && request.credentials !== 'omit' && writeVerifiedCookies(jar, cookies)) {
    return { kind: 'request', request: probe };
  }
  return { kind: 'failure', result: cookieUnsendableResult(cookies.map((cookie) => cookie.name)) };
}

export function execute<Result extends ExecutionResult, S extends string = never>(
  transport: Transport<S>,
  descriptor: OperationDescriptor,
  input: Readonly<Record<string, unknown>>,
  options?: CallOptions,
): Promise<Result>;
export function execute<S extends string = never>(
  transport: Transport<S>,
  descriptor: OperationDescriptor,
  input: Readonly<Record<string, unknown>>,
  options?: CallOptions,
): Promise<ExecutionResult>;
export async function execute<S extends string = never>(
  transport: Transport<S>,
  descriptor: OperationDescriptor,
  input: Readonly<Record<string, unknown>>,
  options?: CallOptions,
): Promise<ExecutionResult> {
  const body: BodySourceHold = { release: NO_BODY_SOURCE };
  try {
    return await executeHolding(transport, descriptor, input, options, body);
  } finally {
    // Still set only when the call ended before fetch resolved, so the caller's source is closed on every such exit at once.
    body.release();
  }
}

// What closes the caller's item source while it is still this client's: from when the body is encoded until fetch resolves.
type BodySourceHold = { release: () => void };

const NO_BODY_SOURCE = (): void => {};

async function executeHolding<S extends string = never>(
  transport: Transport<S>,
  descriptor: OperationDescriptor,
  input: Readonly<Record<string, unknown>>,
  options: CallOptions | undefined,
  body: BodySourceHold,
): Promise<ExecutionResult> {
  let url: URL;
  try {
    url = operationUrl(transport, descriptor, input);
  } catch (cause) {
    return encodeFailure(cause);
  }

  // An operation with no security requirement carries no resolver, so nothing here reaches the
  // selection and credential-serialization machinery.
  let authHeaders: readonly (readonly [string, string])[] = [];
  let selectedAuth: readonly string[] | null = null;
  if (descriptor.security !== null) {
    const resolved = await descriptor.security(transport, descriptor.operationId, options, url);
    if (resolved.kind === 'failure') {
      return resolved.result;
    }
    authHeaders = resolved.headers;
    selectedAuth = resolved.selected;
  }

  let finalRequest: Request;
  let sidecar: Readonly<Record<string, unknown>>;
  let context: OperationContext;
  let cookies: readonly CookieParam[];
  try {
    const serialized: SerializedBody = descriptor.body === null
      ? { body: null, contentType: null }
      : await descriptor.body(input['body']);
    body.release = serialized.release ?? NO_BODY_SOURCE;
    const headers = mergedHeaders(
      transport,
      descriptor,
      input,
      options,
      serialized.contentType,
      authHeaders,
    );
    cookies = operationCookieParams(descriptor, input);
    const splitOptions = fetchOptions(transport, descriptor, options);
    sidecar = splitOptions.sidecar;
    finalRequest = new Request(url, {
      ...splitOptions.standard,
      method: descriptor.method,
      body: serialized.body,
      // After the caller's own fetch options, because a stream body without it is not constructible
      // at all — this is a requirement of the body, not a preference a caller can override.
      ...(serialized.duplex === undefined ? {} : { duplex: serialized.duplex }),
      headers,
      // `signal` is not a standard fetch option this transport forwards, so nothing below can be
      // overridden by omitting it — and omitting it is what an absent signal actually means.
      ...(options?.signal === undefined ? {} : { signal: options.signal }),
    });
    if (finalRequest.signal.aborted) {
      return abortedRequest(finalRequest.signal.reason);
    }
    context = Object.freeze({
      operationId: descriptor.operationId,
      method: descriptor.method,
      url: new URL(finalRequest.url),
      selectedAuth,
    });
  } catch (cause) {
    return encodeFailure(cause);
  }

  try {
    for (const middleware of transport.middleware) {
      if (middleware.onRequest === undefined) {
        continue;
      }
      const replacement = await middleware.onRequest(finalRequest, context);
      // Truthiness, not `!== undefined`: neither that test nor `??` removes `void` when the
      // consumer has `strictNullChecks` off. A Request is never falsy, so no in-contract value
      // changes hands differently.
      if (replacement) {
        finalRequest = replacement;
      }
      assertAllowedHeaders(finalRequest.headers, 'request middleware produced a forbidden header');
    }
    assertAllowedHeaders(finalRequest.headers, 'request middleware produced a forbidden header');
  } catch (cause) {
    return requestMiddlewareFailure(cause);
  }

  if (finalRequest.signal.aborted) {
    return abortedRequest(finalRequest.signal.reason);
  }
  // The operation Cookie is attached here — after middleware header validation — so it is exempt
  // from the forbidden-header check while a caller-injected Cookie stays rejected. The guard builds
  // a fresh Request; probing it disturbs finalRequest's body, so the probe is what gets dispatched.
  let requestToDispatch = finalRequest;
  if (cookies.length !== 0) {
    let plan: CookieRequestPlan;
    try {
      plan = prepareCookieRequest(finalRequest, cookies);
    } catch (cause) {
      // prepareCookieRequest reconstructs the Request (a body-consuming middleware turns that into a
      // TypeError) and touches document.cookie (a hostile getter/setter throws SecurityError). Either
      // would escape the never-throws contract, so map it to the encode-failure shape like the
      // sibling body-serialization and middleware stages.
      return encodeFailure(cause);
    }
    if (plan.kind === 'failure') {
      return plan.result;
    }
    requestToDispatch = plan.request;
  }
  let fetchedResponse: Response;
  try {
    fetchedResponse = await (transport.fetch ?? globalThis.fetch)(requestToDispatch, sidecar);
  } catch (cause) {
    if (finalRequest.signal.aborted) {
      return abortedRequest(finalRequest.signal.reason);
    }
    return networkFailure(cause);
  }
  // Fetch has the body now and reads the rest of it, or cancels it, on its own.
  body.release = NO_BODY_SOURCE;

  const provenanceUrl = fetchedResponse.url || finalRequest.url;
  let finalResponse = fetchedResponse;
  try {
    for (const middleware of transport.middleware) {
      if (middleware.onResponse === undefined) {
        continue;
      }
      const replacement = await middleware.onResponse(finalResponse, context);
      // Truthiness for the same reason as the request loop above.
      if (replacement) {
        finalResponse = replacement;
      }
      if (finalResponse.bodyUsed) {
        throw new TypeError('response middleware consumed the response body');
      }
    }
  } catch (cause) {
    return responseMiddlewareFailure(provenanceUrl, finalResponse, cause);
  }

  const plan = matchedResponsePlan(descriptor, finalResponse.status);
  return assembleResponse(provenanceUrl, finalResponse, plan, finalRequest.signal);
}

export function executeOrThrow<Result extends ExecutionResult, S extends string = never>(
  transport: Transport<S>,
  descriptor: OperationDescriptor,
  input: Readonly<Record<string, unknown>>,
  options?: CallOptions,
): Promise<SuccessEnvelope<Result>>;
export function executeOrThrow<S extends string = never>(
  transport: Transport<S>,
  descriptor: OperationDescriptor,
  input: Readonly<Record<string, unknown>>,
  options?: CallOptions,
): Promise<unknown>;
export async function executeOrThrow<S extends string = never>(
  transport: Transport<S>,
  descriptor: OperationDescriptor,
  input: Readonly<Record<string, unknown>>,
  options?: CallOptions,
): Promise<unknown> {
  return unwrap(await execute(transport, descriptor, input, options));
}
