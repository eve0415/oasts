#!/usr/bin/env bash
# Prove generated clients resolve, bundle, tree-shake, and run as consumed artifacts.
set -euo pipefail

cd "$(dirname "$0")/.."
repo_root=$PWD
binary=target/debug/oasts
runtime_root="$repo_root/crates/oasts-core/runtime"
work=""

finish() {
  status=$?
  trap - EXIT
  if [[ -n "$work" && -d "$work" ]]; then
    rm -rf -- "$work"
  fi
  exit "$status"
}
trap finish EXIT

if [[ ! -x "$binary" ]]; then
  cargo build -p oasts
fi

# Call the tool binaries directly rather than through `pnpm exec`: pnpm's deps-status
# preflight hard-fails under this repo's devEngines pin even when the tools are installed.
esbuild_bin="$runtime_root/node_modules/.bin/esbuild"
rollup_bin="$runtime_root/node_modules/.bin/rollup"
tsc_bin="$runtime_root/node_modules/.bin/tsc"
vite_bin="$runtime_root/node_modules/.bin/vite"
if [[ ! -x "$esbuild_bin" || ! -x "$rollup_bin" || ! -x "$tsc_bin" || ! -x "$vite_bin" ]]; then
  (cd "$runtime_root" && pnpm install)
fi

work=$(mktemp -d)

# Args: work-dir-name import-extension [fixture-dir relative to the repo root] [config file name].
generate_fixture() {
  local name=$1 import_extension=$2
  local source_dir=${3:-fixtures/client-showcase-3.1}
  local config=${4:-oasts.yaml}
  local destination="$work/$name"
  cp -r "$repo_root/$source_dir" "$destination"
  # Glob rather than a hand-kept list: every artifact writes under a `generated*` directory, and a
  # list here silently stops stripping the moment a new one lands. `generated-zod*` was already
  # being missed.
  rm -rf -- "$destination"/generated*
  printf '\nemit:\n  importExtension: "%s"\n' "$import_extension" >>"$destination/$config"
  printf '{"type":"module"}\n' >"$destination/package.json"
  if ! (cd "$destination" && "$repo_root/$binary" generate --config "$config") >"$destination/generate.log" 2>&1; then
    cat "$destination/generate.log" >&2
    return 1
  fi
}

generate_fixture client-showcase-js .js
generate_fixture client-showcase-none none
fixture="$work/client-showcase-js"

whole_entry="$fixture/whole-client.ts"
tree_entry="$fixture/one-operation.ts"
printf '%s\n' \
  'export * from "./generated/client/api.js";' \
  'export * from "./generated/runtime/result.js";' \
  'export * from "./generated/runtime/transport.js";' \
  >"$whole_entry"
printf '%s\n' \
  'import { getPetShowcase } from "./generated/client/operations/getpetshowcase.js";' \
  'import { createTransport } from "./generated/runtime/transport.js";' \
  'export { createTransport, getPetShowcase };' \
  >"$tree_entry"

bundler_log_has_failure_warning() {
  local log=$1
  grep -Eiq 'warning[^[:cntrl:]]*(unresolved|external|missing export)|(unresolved import|unexpected external|missing export)' "$log"
}

run_esbuild() {
  local entry=$1 output=$2 metafile=$3 log=$4
  if ! "$esbuild_bin" "$entry" --bundle --format=esm --platform=neutral --target=es2022 --outfile="$output" --metafile="$metafile" >"$log" 2>&1; then
    cat "$log" >&2
    return 1
  fi
  if bundler_log_has_failure_warning "$log"; then
    cat "$log" >&2
    echo "consume gate: esbuild emitted a resolution/export/external warning" >&2
    return 1
  fi
  node --input-type=module - "$metafile" <<'NODE'
import { readFile } from "node:fs/promises";

const metafile = JSON.parse(await readFile(process.argv[2], "utf8"));
const externalImports = Object.values(metafile.outputs)
  .flatMap((output) => output.imports)
  .filter((imported) => imported.external);
if (externalImports.length > 0) {
  throw new Error(`esbuild left unexpected external imports: ${externalImports.map((item) => item.path).join(", ")}`);
}
NODE
}

vite_config="$work/vite.config.mjs"
cat >"$vite_config" <<'VITE_CONFIG'
function requiredEnvironment(name) {
  const value = process.env[name];
  if (value === undefined || value === "") {
    throw new Error(`${name} is required`);
  }
  return value;
}

const entry = requiredEnvironment("OASTS_VITE_ENTRY");
const outDir = requiredEnvironment("OASTS_VITE_OUT_DIR");
const fileName = requiredEnvironment("OASTS_VITE_FILE_NAME");
const minify = process.env.OASTS_VITE_MINIFY === "true" ? "esbuild" : false;
const fatalWarning = /unresolved|external|missing export/iu;

export default {
  logLevel: "info",
  build: {
    target: "es2022",
    lib: {
      entry,
      formats: ["es"],
      fileName: () => fileName,
    },
    outDir,
    emptyOutDir: false,
    minify,
    rollupOptions: {
      external: () => false,
      onwarn(warning, defaultHandler) {
        const detail = `${String(warning.code)}: ${warning.message}`;
        if (
          warning.code === "UNRESOLVED_IMPORT" ||
          warning.code === "MISSING_EXPORT" ||
          fatalWarning.test(detail)
        ) {
          throw new Error(`fatal Rollup warning: ${detail}`);
        }
        defaultHandler(warning);
      },
      output: {
        inlineDynamicImports: true,
      },
      plugins: [
        {
          name: "oasts-no-external-imports",
          generateBundle(_options, bundle) {
            for (const output of Object.values(bundle)) {
              if (
                output.type === "chunk" &&
                (output.imports.length > 0 || output.dynamicImports.length > 0)
              ) {
                this.error(
                  `unexpected emitted imports in ${output.fileName}: ${[
                    ...output.imports,
                    ...output.dynamicImports,
                  ].join(", ")}`,
                );
              }
            }
          },
        },
      ],
    },
  },
};
VITE_CONFIG

run_vite() {
  local entry=$1 out_dir=$2 file_name=$3 minify=$4 log=$5
  if ! OASTS_VITE_ENTRY="$entry" \
    OASTS_VITE_OUT_DIR="$out_dir" \
    OASTS_VITE_FILE_NAME="$file_name" \
    OASTS_VITE_MINIFY="$minify" \
    "$vite_bin" build --config "$vite_config" >"$log" 2>&1; then
    cat "$log" >&2
    return 1
  fi
  if bundler_log_has_failure_warning "$log"; then
    cat "$log" >&2
    echo "consume gate: Vite/Rollup emitted a resolution/export/external warning" >&2
    return 1
  fi
  if [[ ! -f "$out_dir/$file_name" ]]; then
    cat "$log" >&2
    echo "consume gate: Vite did not emit $out_dir/$file_name" >&2
    return 1
  fi
}

bundle_dir="$work/bundles"
mkdir -p "$bundle_dir"
esbuild_bundle="$bundle_dir/esbuild-whole.mjs"
vite_bundle="$bundle_dir/vite-whole.mjs"
run_esbuild "$whole_entry" "$esbuild_bundle" "$work/esbuild-whole.json" "$work/esbuild-whole.log"
run_vite "$whole_entry" "$bundle_dir" "$(basename "$vite_bundle")" false "$work/vite-whole.log"
echo "ok: bundler matrix (esbuild ESM + Vite 7 library ESM through Rollup)"

tree_bundle="$bundle_dir/vite-one.mjs"
run_vite "$tree_entry" "$bundle_dir" "$(basename "$tree_bundle")" true "$work/vite-tree.log"
tree_report=$(
  node --input-type=module - "$fixture/generated/client/operations" getPetShowcase "$tree_bundle" <<'NODE'
import { readFile, readdir } from "node:fs/promises";
import path from "node:path";

const operationsDirectory = process.argv[2];
const selectedOperationId = process.argv[3];
const bundlePath = process.argv[4];
const operationFiles = (await readdir(operationsDirectory))
  .filter((name) => name.endsWith(".ts"))
  .sort();
const operations = [];

for (const file of operationFiles) {
  const source = await readFile(path.join(operationsDirectory, file), "utf8");
  const descriptor = source.match(
    /const descriptor: OperationDescriptor = \{[\s\S]*?\n  operationId: "([^"]+)",[\s\S]*?\n  method: "[A-Z]+",\n  path: (\[[\s\S]*?\n  \]),\n  params:/u,
  );
  const sourcePointer = source.match(
    /^\/\/ Source: .*#\/paths\/(.+)\/(?:get|put|post|delete|patch|head|options|trace)$/mu,
  );
  if (descriptor === null || sourcePointer === null) {
    throw new Error(`could not derive operation metadata from ${file}`);
  }
  const operationId = descriptor[1];
  const descriptorPath = descriptor[2];
  const encodedPath = sourcePointer[1];
  if (operationId === undefined || descriptorPath === undefined || encodedPath === undefined) {
    throw new Error(`incomplete operation metadata in ${file}`);
  }
  operations.push({
    operationId,
    pathTemplate: encodedPath.replaceAll("~1", "/").replaceAll("~0", "~"),
    pathSignature: `path:${descriptorPath
      .replaceAll(/,\s*\]/gu, "]")
      .replaceAll(/\s/gu, "")
      .replace(/,+$/u, "")},`,
  });
}

if (operations.length < 3) {
  throw new Error(`tree-shaking fixture has only ${String(operations.length)} operations`);
}
const selected = operations.find((operation) => operation.operationId === selectedOperationId);
if (selected === undefined) {
  throw new Error(`selected operation ${selectedOperationId} is missing`);
}
const compactBundle = (await readFile(bundlePath, "utf8")).replaceAll(/\s/gu, "");
const includesSelectedId = compactBundle.includes(JSON.stringify(selected.operationId));
const includesSelectedPath = compactBundle.includes(selected.pathSignature);
if (!includesSelectedId || !includesSelectedPath) {
  throw new Error(
    `selected operation ${selected.operationId} or ${selected.pathTemplate} was tree-shaken (id=${String(includesSelectedId)}, path=${String(includesSelectedPath)})`,
  );
}

const otherOperations = operations.filter(
  (operation) => operation.operationId !== selectedOperationId,
);
for (const operation of otherOperations) {
  if (
    compactBundle.includes(JSON.stringify(operation.operationId)) ||
    compactBundle.includes(operation.pathSignature)
  ) {
    throw new Error(
      `tree-shaken bundle still contains ${operation.operationId} (${operation.pathTemplate})`,
    );
  }
}
process.stdout.write(`${String(otherOperations.length)} other generated path templates absent`);
NODE
)
tree_bytes=$(wc -c <"$tree_bundle")
echo "ok: tree-shaking ($tree_report; $((tree_bytes)) bytes, report-only)"

# The tanstack key factory exports one flat binding per path node *and* a composed `keys` object.
# The flat bindings exist solely so an operation module can import one leaf: a bundler cannot drop
# unused properties of an object it references at all, so a module reaching through `keys` would
# retain every path's key data. That is a claim about bundler behaviour, so it is asserted here
# rather than measured in client-size.sh — a number that drifts upward reads as noise, a bundle
# that still contains another path's binding is a defect.
generate_fixture tanstack-tree-js .js fixtures/tanstack-showcase-3.1 oasts-tanstack.yaml
tanstack_fixture="$work/tanstack-tree-js"
tanstack_entry="$tanstack_fixture/one-query.ts"
printf '%s\n' \
  'import { getPetQuery } from "./generated-tanstack/tanstack/operations/getpet.js";' \
  'import { createTransport } from "./generated-tanstack/runtime/transport.js";' \
  'export { createTransport, getPetQuery };' \
  >"$tanstack_entry"
tanstack_bundle="$bundle_dir/vite-tanstack-one.mjs"
run_vite "$tanstack_entry" "$bundle_dir" "$(basename "$tanstack_bundle")" true "$work/vite-tanstack.log"
tanstack_report=$(
  node --input-type=module - "$tanstack_fixture/generated-tanstack/tanstack/keys.ts" apiPetsByPetId "$tanstack_bundle" <<'NODE'
import { readFile } from "node:fs/promises";

const keysPath = process.argv[2];
const selectedBinding = process.argv[3];
const bundlePath = process.argv[4];

// Binding *names* are renamed by the minifier, so this asserts on the key data instead: the string
// literals each path node contributes to its key. Those are the payload the flat-binding split
// exists to keep out of a bundle that did not ask for them, and they survive minification because
// they are data rather than identifiers.
const keysSource = await readFile(keysPath, "utf8");
const bindings = [...keysSource.matchAll(/^export const (\w+) = (?:\([^)]*\) => )?(\[.*\]) as const;$/gmu)]
  .map(([, name, key]) => ({ name, literals: [...key.matchAll(/"([^"]*)"/gu)].map((m) => m[1]) }));
if (bindings.length < 5) {
  throw new Error(`key factory has only ${String(bindings.length)} flat bindings`);
}
const selected = bindings.find((binding) => binding.name === selectedBinding);
if (selected === undefined) {
  throw new Error(`selected binding ${selectedBinding} is missing from ${keysPath}`);
}

const bundle = await readFile(bundlePath, "utf8");
const present = (literal) => bundle.includes(JSON.stringify(literal));

const missing = selected.literals.filter((literal) => !present(literal));
if (missing.length !== 0) {
  throw new Error(`the imported query's own key data was tree-shaken: ${missing.join(", ")}`);
}

// Only literals no surviving binding legitimately needs. `"api"` and `"pets"` are on the selected
// binding's own path, so their presence proves nothing either way and they are not evidence.
const ownLiterals = new Set(selected.literals);
const foreign = [
  ...new Set(
    bindings
      .filter((binding) => binding.name !== selectedBinding)
      .flatMap((binding) => binding.literals)
      .filter((literal) => !ownLiterals.has(literal)),
  ),
];
if (foreign.length < 5) {
  throw new Error(`only ${String(foreign.length)} foreign key literals to test against`);
}
const retained = foreign.filter(present);
if (retained.length !== 0) {
  throw new Error(
    `bundle still contains key data for unrelated paths: ${retained.map((l) => JSON.stringify(l)).join(", ")}`,
  );
}
process.stdout.write(
  `${String(bindings.length - 1)} other path-node bindings' key data absent (${String(foreign.length)} literals checked)`,
);
NODE
)
tanstack_bytes=$(wc -c <"$tanstack_bundle")
echo "ok: tanstack tree-shaking ($tanstack_report; $((tanstack_bytes)) bytes, report-only)"

typecheck_generated() {
  local generated_root=$1 module=$2 resolution=$3
  local sources=()
  mapfile -t sources < <(find "$generated_root" -type f -name '*.ts' -print | sort)
  "$tsc_bin" \
    --strict \
    --noEmit \
    --skipLibCheck false \
    --target es2022 \
    --module "$module" \
    --moduleResolution "$resolution" \
    "${sources[@]}"
}

typecheck_generated "$work/client-showcase-js/generated" esnext bundler
typecheck_generated "$work/client-showcase-js/generated" nodenext nodenext
typecheck_generated "$work/client-showcase-none/generated" esnext bundler
none_nodenext_log="$work/none-nodenext.log"
if typecheck_generated "$work/client-showcase-none/generated" nodenext nodenext >"$none_nodenext_log" 2>&1; then
  echo "consume gate: emit.importExtension none unexpectedly resolved under nodenext" >&2
  exit 1
fi
if ! grep -Eq 'error TS283[45]: Relative import paths need explicit file extensions' "$none_nodenext_log"; then
  cat "$none_nodenext_log" >&2
  echo "consume gate: none/nodenext failed for an unexpected reason" >&2
  exit 1
fi
echo "ok: module resolution (.js/bundler pass, .js/nodenext pass, none/bundler pass, none/nodenext expected fail)"

node --input-type=module - "$vite_bundle" "$repo_root/crates/oasts-core/runtime/test-e2e/harness.ts" <<'NODE'
import assert from "node:assert/strict";
import { pathToFileURL } from "node:url";

const clientModule = await import(pathToFileURL(process.argv[2]).href);
const harnessModule = await import(pathToFileURL(process.argv[3]).href);
const createTransport = harnessModule.requiredFunction(clientModule, "createTransport");
const api = harnessModule.requiredRecord(clientModule.api, "bundled aggregate api");
const getPetShowcase = harnessModule.requiredFunction(api, "getPetShowcase");
const server = harnessModule.createScriptedServer();
let started = false;

try {
  server.scriptRoute("GET", "/pets/p_123", {
    status: 200,
    headers: [["Content-Type", "application/json"]],
    body: Buffer.from('{"id":"p_123","name":"Bundled"}'),
  });
  const baseUrl = await server.start();
  started = true;
  const transport = createTransport({
    baseUrl,
    headers: { "X-Consume-Gate": "vite-bundle" },
  });
  const result = harnessModule.requiredRecord(
    await getPetShowcase(transport, { path: { petId: "p_123" } }),
    "bundled client result",
  );
  assert.equal(server.requests.length, 1);
  const received = server.requiredRequest(0);
  assert.equal(received.method, "GET");
  assert.equal(received.url, "/pets/p_123");
  assert.equal(
    harnessModule.requestHeader(received, "Accept"),
    "application/json, text/plain",
  );
  assert.equal(
    harnessModule.requestHeader(received, "X-Consume-Gate"),
    "vite-bundle",
  );
  assert.equal(result.outcome, 200);
  assert.equal(result.ok, true);
  assert.deepEqual(result.data, { id: "p_123", name: "Bundled" });
} finally {
  if (started) {
    await server.stop();
  }
}
NODE
echo "ok: runtime consumption (Vite-built ESM bundle, no node:module resolution hook)"

# A QUERY request end to end through consumed output: the generated client sends it with its body, and the generated MSW handler — which matches through MSW's HttpHandler with a method string, since `http` has no QUERY factory — answers it under `setupServer`. `msw` stays external so the handler and `setupServer` resolve one copy, the runtime workspace's install linked beside the tree.
generate_fixture methods-js .js fixtures/methods-3.2 oasts-msw.yaml
methods_fixture="$work/methods-js"
ln -s "$runtime_root/node_modules" "$methods_fixture/node_modules"
printf '%s\n' \
  'export { searchItems } from "./generated-msw/client/operations/searchitems.js";' \
  'export { createTransport } from "./generated-msw/runtime/transport.js";' \
  'export { searchItemsHandler } from "./generated-msw/msw/handlers/searchitems.js";' \
  'export { setupServer } from "msw/node";' \
  >"$methods_fixture/query-entry.ts"
query_bundle="$methods_fixture/query-bundle.mjs"
if ! "$esbuild_bin" "$methods_fixture/query-entry.ts" --bundle --format=esm --platform=node \
  --target=es2022 --packages=external --outfile="$query_bundle" >"$work/esbuild-query.log" 2>&1; then
  cat "$work/esbuild-query.log" >&2
  exit 1
fi
node --input-type=module - "$query_bundle" <<'NODE'
import assert from "node:assert/strict";
import { pathToFileURL } from "node:url";

const bundle = await import(pathToFileURL(process.argv[2]).href);
const baseUrl = "https://methods.example.test/v1";
const seen = [];
const server = bundle.setupServer(
  bundle.searchItemsHandler(({ request, body, respond }) => {
    seen.push([request.method, body]);
    return respond({
      match: 200,
      status: 200,
      contentType: "application/json",
      body: [{ id: "i1", name: body.term }],
    });
  }, { baseUrl }),
);
server.listen({ onUnhandledFrame: "error" });
try {
  const result = await bundle.searchItems(bundle.createTransport({ baseUrl }), { body: { term: "lamp" } });
  assert.equal(result.ok, true);
  assert.equal(result.status, 200);
  assert.deepEqual(result.data, [{ id: "i1", name: "lamp" }]);
  assert.deepEqual(seen, [["QUERY", { term: "lamp" }]]);
} finally {
  server.close();
}
NODE
echo "ok: QUERY round trip (generated client to generated MSW handler under setupServer)"

# An OpenAPI 3.2 querystring and a `style: cookie` array end to end through consumed output.
# The wire query and the Cookie header are compared byte for byte with OAS 3.2 §4.12.8 and §4.12.6, except that a form space travels as `%20` where the spec's example writes `+`, which §4.12.4 allows.
generate_fixture params-js .js fixtures/params-3.2 oasts-msw.yaml
params_fixture="$work/params-js"
ln -s "$runtime_root/node_modules" "$params_fixture/node_modules"
printf '%s\n' \
  'export { searchByForm } from "./generated-msw/client/operations/searchbyform.js";' \
  'export { getPreferences } from "./generated-msw/client/operations/getpreferences.js";' \
  'export { createTransport } from "./generated-msw/runtime/transport.js";' \
  'export { searchByFormHandler } from "./generated-msw/msw/handlers/searchbyform.js";' \
  'export { getPreferencesHandler } from "./generated-msw/msw/handlers/getpreferences.js";' \
  'export { setupServer } from "msw/node";' \
  >"$params_fixture/params-entry.ts"
params_bundle="$params_fixture/params-bundle.mjs"
if ! "$esbuild_bin" "$params_fixture/params-entry.ts" --bundle --format=esm --platform=node \
  --target=es2022 --packages=external --outfile="$params_bundle" >"$work/esbuild-params.log" 2>&1; then
  cat "$work/esbuild-params.log" >&2
  exit 1
fi
node --input-type=module - "$params_bundle" <<'NODE'
import assert from "node:assert/strict";
import { pathToFileURL } from "node:url";

const bundle = await import(pathToFileURL(process.argv[2]).href);
const baseUrl = "https://params.example.test/v1";
const seen = [];
const matched = (respond) =>
  respond({ match: 200, status: 200, contentType: "application/json", body: { count: 1 } });
const server = bundle.setupServer(
  bundle.searchByFormHandler(({ request, querystring, respond }) => {
    seen.push(["query", new URL(request.url).search, querystring]);
    return matched(respond);
  }, { baseUrl }),
  bundle.getPreferencesHandler(({ request, cookies, respond }) => {
    seen.push(["cookie", request.headers.get("cookie"), cookies.color]);
    return matched(respond);
  }, { baseUrl }),
);
server.listen({ onUnhandledFrame: "error" });
try {
  const transport = bundle.createTransport({ baseUrl });
  const form = await bundle.searchByForm(transport, { querystring: { foo: "a + b", bar: true } });
  assert.equal(form.ok, true, JSON.stringify(form));
  const cookie = await bundle.getPreferences(transport, {
    cookie: { color: ["blue", "black", "brown"] },
  });
  assert.equal(cookie.ok, true, JSON.stringify(cookie));
  assert.deepEqual(seen, [
    ["query", "?foo=a%20%2B%20b&bar=true", { foo: "a + b", bar: true }],
    ["cookie", "color=blue; color=black; color=brown", ["blue", "black", "brown"]],
  ]);
  // Cookies are ambient, so the exploded `rgb` object claims only its declared properties: an unrelated cookie leaves it absent, and neither it nor the `sid` API key cookie is folded in.
  const rgbSeen = [];
  server.use(
    bundle.getPreferencesHandler(({ cookies, respond }) => {
      rgbSeen.push(cookies.rgb ?? null);
      return matched(respond);
    }, { baseUrl }),
  );
  for (const cookie of ["theme=dark; session=abc", "R=1; G=2; B=3; session=abc", "sid=k; R=1; G=2; B=3"]) {
    const response = await fetch(`${baseUrl}/preferences`, { headers: { cookie } });
    assert.equal(response.status, 200, cookie);
  }
  assert.deepEqual(rgbSeen, [null, { R: 1, G: 2, B: 3 }, { R: 1, G: 2, B: 3 }]);
} finally {
  server.close();
}
NODE
echo "ok: querystring and style: cookie round trip (generated client to generated MSW handler under setupServer)"

# OpenAPI 3.2 sequential media end to end through consumed output: a JSON Lines and an RFC 7464 JSON text sequence response, each framed by the generated MSW handler from the items its resolver returns and decoded by the generated client, and a JSON Lines request body framed by the client and decoded by the handler.
# A transport `fetch` wrapper keeps a copy of each body, so the bytes on the wire are compared literally as well as the decoded items.
generate_fixture streaming-js .js fixtures/streaming-3.2 oasts-msw.yaml
streaming_fixture="$work/streaming-js"
ln -s "$runtime_root/node_modules" "$streaming_fixture/node_modules"
printf '%s\n' \
  'export { watchFeed } from "./generated-msw/client/operations/watchfeed.js";' \
  'export { watchNotices } from "./generated-msw/client/operations/watchnotices.js";' \
  'export { uploadTicks } from "./generated-msw/client/operations/uploadticks.js";' \
  'export { createTransport } from "./generated-msw/runtime/transport.js";' \
  'export { watchFeedHandler } from "./generated-msw/msw/handlers/watchfeed.js";' \
  'export { watchNoticesHandler } from "./generated-msw/msw/handlers/watchnotices.js";' \
  'export { uploadTicksHandler } from "./generated-msw/msw/handlers/uploadticks.js";' \
  'export { setupServer } from "msw/node";' \
  >"$streaming_fixture/streaming-entry.ts"
streaming_bundle="$streaming_fixture/streaming-bundle.mjs"
if ! "$esbuild_bin" "$streaming_fixture/streaming-entry.ts" --bundle --format=esm --platform=node \
  --target=es2022 --packages=external --outfile="$streaming_bundle" >"$work/esbuild-streaming.log" 2>&1; then
  cat "$work/esbuild-streaming.log" >&2
  exit 1
fi
node --input-type=module - "$streaming_bundle" <<'NODE'
import assert from "node:assert/strict";
import { pathToFileURL } from "node:url";

const bundle = await import(pathToFileURL(process.argv[2]).href);
const baseUrl = "https://stream.example.test";
const received = [];
const server = bundle.setupServer(
  bundle.watchFeedHandler(
    ({ respond }) =>
      respond({
        match: 200,
        status: 200,
        contentType: "application/jsonl",
        body: (function* () {
          yield { seq: 1, at: "2026-01-01T00:00:00Z" };
          yield { seq: 2, at: "2026-01-01T00:00:01Z" };
          yield { seq: 3, at: "2026-01-01T00:00:02Z" };
        })(),
      }),
    { baseUrl },
  ),
  bundle.watchNoticesHandler(
    ({ respond }) =>
      respond({
        match: 200,
        status: 200,
        contentType: "application/json-seq",
        body: (async function* () {
          yield { reason: "maintenance" };
          yield { reason: "upgrade" };
        })(),
      }),
    { baseUrl },
  ),
  bundle.uploadTicksHandler(
    async ({ body, respond }) => {
      for await (const item of body) {
        received.push(item);
      }
      return respond({ match: 204, status: 204 });
    },
    { baseUrl },
  ),
);
server.listen({ onUnhandledFrame: "error" });
const wire = [];
const transport = bundle.createTransport({
  baseUrl,
  fetch: async (request) => {
    const sent = request.body === null ? null : request.clone().text();
    const response = await globalThis.fetch(request);
    wire.push({ sent: await sent, response: response.clone() });
    return response;
  },
});
const collect = async (items) => {
  const seen = [];
  for await (const item of items) {
    seen.push(item);
  }
  return seen;
};
try {
  const feed = await bundle.watchFeed(transport, {});
  assert.equal(feed.ok, true, JSON.stringify(feed));
  assert.equal(feed.status, 200);
  assert.deepEqual(await collect(feed.data), [
    { seq: 1, at: "2026-01-01T00:00:00Z" },
    { seq: 2, at: "2026-01-01T00:00:01Z" },
    { seq: 3, at: "2026-01-01T00:00:02Z" },
  ]);
  assert.equal(
    await wire[0].response.text(),
    '{"seq":1,"at":"2026-01-01T00:00:00Z"}\n{"seq":2,"at":"2026-01-01T00:00:01Z"}\n{"seq":3,"at":"2026-01-01T00:00:02Z"}\n',
  );

  const notices = await bundle.watchNotices(transport, {});
  assert.equal(notices.ok, true, JSON.stringify(notices));
  assert.equal(notices.status, 200);
  assert.deepEqual(await collect(notices.data), [{ reason: "maintenance" }, { reason: "upgrade" }]);
  assert.equal(await wire[1].response.text(), '\u001e{"reason":"maintenance"}\n\u001e{"reason":"upgrade"}\n');

  const upload = await bundle.uploadTicks(transport, {
    body: [
      { seq: 7, at: "2026-02-01T00:00:00Z" },
      { seq: 8, at: "2026-02-01T00:00:01Z" },
    ],
  });
  assert.equal(upload.ok, true, JSON.stringify(upload));
  assert.equal(upload.status, 204);
  assert.deepEqual(received, [
    { seq: 7, at: "2026-02-01T00:00:00Z" },
    { seq: 8, at: "2026-02-01T00:00:01Z" },
  ]);
  assert.equal(wire[2].sent, '{"seq":7,"at":"2026-02-01T00:00:00Z"}\n{"seq":8,"at":"2026-02-01T00:00:01Z"}\n');
  assert.equal(wire.length, 3);
} finally {
  server.close();
}
NODE
echo "ok: JSON Lines and JSON text sequence round trip (generated client to generated MSW handler under setupServer)"

# OpenAPI 3.2 multipart bodies ordered by position end to end through consumed output: unnamed parts (§4.15.4.6), parts with a required header whose media mixes text and bytes (§4.15.4.7), a nested multipart/mixed part (§4.15.4.10) and multipart/form-data modelled as an array, each encoded by the generated client and decoded by the generated MSW handler, and three responses decoded by the generated client.
# A transport `fetch` wrapper keeps a copy of each request body as bytes, so the wire text is compared literally with the boundary the encoder chose substituted in.
generate_fixture encoding-js .js fixtures/encoding-3.2 oasts-msw.yaml
encoding_fixture="$work/encoding-js"
ln -s "$runtime_root/node_modules" "$encoding_fixture/node_modules"
printf '%s\n' \
  'export { uploadDocument } from "./generated-msw/client/operations/uploaddocument.js";' \
  'export { publishPage } from "./generated-msw/client/operations/publishpage.js";' \
  'export { sendBundle } from "./generated-msw/client/operations/sendbundle.js";' \
  'export { readDocument } from "./generated-msw/client/operations/readdocument.js";' \
  'export { submitForm } from "./generated-msw/client/operations/submitform.js";' \
  'export { readMixed } from "./generated-msw/client/operations/readmixed.js";' \
  'export { readPage } from "./generated-msw/client/operations/readpage.js";' \
  'export { sendDigest } from "./generated-msw/client/operations/senddigest.js";' \
  'export { createTransport } from "./generated-msw/runtime/transport.js";' \
  'export { uploadDocumentHandler } from "./generated-msw/msw/handlers/uploaddocument.js";' \
  'export { publishPageHandler } from "./generated-msw/msw/handlers/publishpage.js";' \
  'export { sendBundleHandler } from "./generated-msw/msw/handlers/sendbundle.js";' \
  'export { readDocumentHandler } from "./generated-msw/msw/handlers/readdocument.js";' \
  'export { submitFormHandler } from "./generated-msw/msw/handlers/submitform.js";' \
  'export { readMixedHandler } from "./generated-msw/msw/handlers/readmixed.js";' \
  'export { readPageHandler } from "./generated-msw/msw/handlers/readpage.js";' \
  'export { sendDigestHandler } from "./generated-msw/msw/handlers/senddigest.js";' \
  'export { HttpResponse } from "msw";' \
  'export { setupServer } from "msw/node";' \
  >"$encoding_fixture/encoding-entry.ts"
encoding_bundle="$encoding_fixture/encoding-bundle.mjs"
if ! "$esbuild_bin" "$encoding_fixture/encoding-entry.ts" --bundle --format=esm --platform=node \
  --target=es2022 --packages=external --outfile="$encoding_bundle" >"$work/esbuild-encoding.log" 2>&1; then
  cat "$work/esbuild-encoding.log" >&2
  exit 1
fi
node --input-type=module - "$encoding_bundle" <<'NODE'
import assert from "node:assert/strict";
import { pathToFileURL } from "node:url";

const bundle = await import(pathToFileURL(process.argv[2]).href);
const baseUrl = "https://encoding.example.test";
// The PNG signature, whose CR LF, SUB and LF bytes would not survive a text round trip.
const png = Uint8Array.of(0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a);
const pngText = "\x89PNG\r\n\x1a\n";
const meta = { author: "Ada Lovelace", created: "1843-10-01", license: "CC-BY-4.0" };
const metaJson = '{"author":"Ada Lovelace","created":"1843-10-01","license":"CC-BY-4.0"}';
const received = [];
const latin1 = (bytes) => Buffer.from(bytes).toString("latin1");
const fromLatin1 = (text) => new Uint8Array(Buffer.from(text, "latin1"));
const server = bundle.setupServer(
  bundle.uploadDocumentHandler(({ body, respond }) => {
    received.push(body);
    return respond({ match: 204, status: 204 });
  }, { baseUrl }),
  bundle.publishPageHandler(({ body, respond }) => {
    received.push(body);
    return respond({ match: 204, status: 204 });
  }, { baseUrl }),
  bundle.sendBundleHandler(({ body, respond }) => {
    received.push(body);
    return respond({ match: 204, status: 204 });
  }, { baseUrl }),
  bundle.submitFormHandler(({ body, respond }) => {
    received.push(body);
    return respond({ match: 204, status: 204 });
  }, { baseUrl }),
  bundle.sendDigestHandler(({ body, respond }) => {
    received.push(body);
    return respond({ match: 204, status: 204 });
  }, { baseUrl }),
  // A buffered multipart response is bytes the resolver frames itself, so it answers with its own Response carrying the boundary.
  bundle.readDocumentHandler(
    () =>
      new bundle.HttpResponse(
        fromLatin1(
          // The first part's delimiter and header lines end in LF alone, which a lenient reader accepts.
          `--doc\nContent-Type: application/json\n\n${metaJson}\n--doc\r\nContent-Type: image/png\r\n\r\n${pngText}\r\n--doc--\r\n`,
        ),
        { status: 200, headers: { "Content-Type": "multipart/mixed; boundary=doc" } },
      ),
    { baseUrl },
  ),
  bundle.readMixedHandler(
    () =>
      new bundle.HttpResponse(
        fromLatin1(
          '--outer\r\nContent-Type: application/json\r\n\r\n{"kind":"cover"}\r\n' +
            '--outer\r\nContent-Type: multipart/mixed; boundary=inner\r\n\r\n--inner\r\nContent-Type: text/plain\r\n\r\nleaf\r\n--inner--\r\n' +
            "--outer\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nnote\r\n" +
            `--outer\r\nContent-Type: application/x-unknown\r\n\r\n${pngText}\r\n` +
            "--outer--\r\n",
        ),
        { status: 200, headers: { "Content-Type": "multipart/mixed; boundary=outer" } },
      ),
    { baseUrl },
  ),
  bundle.readPageHandler(
    () =>
      new bundle.HttpResponse(
        fromLatin1(
          "--page\r\nContent-Type: text/html\r\nContent-Location: https://encoding.example.test/index.html\r\n\r\n<p>hi</p>\r\n" +
            "--page\r\nContent-Type: text/css\r\nContent-Location: https://encoding.example.test/site.css\r\n\r\np {}\r\n" +
            `--page\r\nContent-Type: image/png\r\nContent-Location: https://encoding.example.test/logo.png\r\n\r\n${pngText}\r\n` +
            "--page--\r\n",
        ),
        { status: 200, headers: { "Content-Type": 'multipart/related; type="text/html"; boundary=page' } },
      ),
    { baseUrl },
  ),
);
server.listen({ onUnhandledFrame: "error" });
const wire = [];
const transport = bundle.createTransport({
  baseUrl,
  fetch: async (request) => {
    const sent = request.body === null ? null : request.clone().arrayBuffer();
    wire.push({ contentType: request.headers.get("content-type"), sent: sent === null ? null : latin1(await sent) });
    return globalThis.fetch(request);
  },
});
// The encoder chooses the boundary, so it is read from the Content-Type and substituted into the expected text.
const boundaryOf = (contentType, media) => {
  assert.ok(contentType.startsWith(`${media}; boundary=oxb-`), contentType);
  return contentType.slice(`${media}; boundary=`.length);
};
try {
  // 1. Unnamed parts in order, each with only its Content-Type: the JSON metadata and the image under the type the caller chose from `image/*`, which wins over the Blob's own type.
  const upload = await bundle.uploadDocument(transport, {
    body: [meta, { body: new Blob([png], { type: "application/octet-stream" }), contentType: "image/png" }],
  });
  assert.equal(upload.ok, true, JSON.stringify(upload));
  assert.equal(upload.status, 204);
  const upBoundary = boundaryOf(wire[0].contentType, "multipart/mixed");
  assert.equal(
    wire[0].sent,
    `--${upBoundary}\r\nContent-Type: application/json\r\n\r\n${metaJson}\r\n--${upBoundary}\r\nContent-Type: image/png\r\n\r\n${pngText}\r\n--${upBoundary}--`,
  );
  assert.deepEqual(received[0], [meta, png]);

  // 2. Every part of the page carries its required Content-Location header, and the outer media keeps its `type` parameter; past the root, the stylesheet is sent as text and the image, under the type the caller chose from `image/*`, as its bytes.
  const page = await bundle.publishPage(transport, {
    body: [
      { body: "<p>hi</p>", headers: { "Content-Location": "https://encoding.example.test/index.html" } },
      { body: "p {}", contentType: "text/css", headers: { "Content-Location": "https://encoding.example.test/site.css" } },
      {
        body: new Blob([png], { type: "image/png" }),
        contentType: "image/png",
        headers: { "Content-Location": "https://encoding.example.test/logo.png" },
      },
    ],
  });
  assert.equal(page.ok, true, JSON.stringify(page));
  const pageBoundary = boundaryOf(wire[1].contentType, 'multipart/related; type="text/html"');
  assert.equal(
    wire[1].sent,
    `--${pageBoundary}\r\nContent-Type: text/html\r\nContent-Location: https://encoding.example.test/index.html\r\n\r\n<p>hi</p>\r\n` +
      `--${pageBoundary}\r\nContent-Type: text/css\r\nContent-Location: https://encoding.example.test/site.css\r\n\r\np {}\r\n` +
      `--${pageBoundary}\r\nContent-Type: image/png\r\nContent-Location: https://encoding.example.test/logo.png\r\n\r\n${pngText}\r\n--${pageBoundary}--`,
  );
  assert.deepEqual(received[1], ["<p>hi</p>", "p {}", png]);

  // 3. The second part is itself a multipart/mixed body with its own boundary, and the handler receives its parts as a nested tuple.
  const sent = await bundle.sendBundle(transport, {
    body: [[1, 2], ["<doc/>", "leaf", new Blob([png], { type: "image/png" })]],
  });
  assert.equal(sent.ok, true, JSON.stringify(sent));
  const outer = boundaryOf(wire[2].contentType, "multipart/mixed");
  const innerMatch = /Content-Type: multipart\/mixed; boundary=(oxb-[^\r]+)\r\n/.exec(wire[2].sent);
  assert.notEqual(innerMatch, null, wire[2].sent);
  const inner = innerMatch[1];
  assert.notEqual(inner, outer);
  assert.equal(
    wire[2].sent,
    `--${outer}\r\nContent-Type: application/json\r\n\r\n[1,2]\r\n` +
      `--${outer}\r\nContent-Type: multipart/mixed; boundary=${inner}\r\n\r\n` +
      `--${inner}\r\nContent-Type: application/xml\r\n\r\n<doc/>\r\n--${inner}\r\nContent-Type: text/plain\r\n\r\nleaf\r\n` +
      `--${inner}\r\nContent-Type: image/png\r\n\r\n${pngText}\r\n--${inner}--\r\n--${outer}--`,
  );
  assert.deepEqual(received[2], [[1, 2], ["<doc/>", "leaf", png]]);

  // 4. The client decodes the parts by position: the JSON metadata, then the image as bytes.
  const document = await bundle.readDocument(transport, {});
  assert.equal(document.ok, true, JSON.stringify(document));
  assert.deepEqual(document.data, [meta, png]);

  // 5. Form data modelled as an array: each part is named after its item's property, in order, a named File carries its filename, and the handler receives the one-member objects.
  const form = await bundle.submitForm(transport, {
    body: [{ meta }, { file: new File([png], "scan.png", { type: "image/png" }) }, { note: "first" }, { note: "second" }],
  });
  assert.equal(form.ok, true, JSON.stringify(form));
  const formBoundary = boundaryOf(wire[4].contentType, "multipart/form-data");
  assert.equal(
    wire[4].sent,
    `--${formBoundary}\r\nContent-Disposition: form-data; name="meta"\r\nContent-Type: application/json\r\n\r\n${metaJson}\r\n` +
      `--${formBoundary}\r\nContent-Disposition: form-data; name="file"; filename="scan.png"\r\nContent-Type: image/png\r\n\r\n${pngText}\r\n` +
      `--${formBoundary}\r\nContent-Disposition: form-data; name="note"\r\nContent-Type: text/plain\r\n\r\nfirst\r\n` +
      `--${formBoundary}\r\nContent-Disposition: form-data; name="note"\r\nContent-Type: text/plain\r\n\r\nsecond\r\n--${formBoundary}--`,
  );
  assert.deepEqual(received[3], [{ meta }, { file: png }, { note: "first" }, { note: "second" }]);

  // 6. With no schema, each part decodes by its own Content-Type: JSON as JSON, a text media as a string, and a nested multipart part or a media oasts does not know as its raw bytes.
  const mixed = await bundle.readMixed(transport, {});
  assert.equal(mixed.ok, true, JSON.stringify(mixed));
  assert.deepEqual(mixed.data, [
    { kind: "cover" },
    fromLatin1("--inner\r\nContent-Type: text/plain\r\n\r\nleaf\r\n--inner--"),
    "note",
    png,
  ]);

  // 7. Past the root, each part of the page decodes by the media its Content-Type matches: the stylesheet as text and the image as bytes, each with its Content-Location header as received.
  const pageRead = await bundle.readPage(transport, {});
  assert.equal(pageRead.ok, true, JSON.stringify(pageRead));
  assert.deepEqual(pageRead.data, [
    { body: "<p>hi</p>", headers: { "Content-Location": "https://encoding.example.test/index.html" } },
    { body: "p {}", headers: { "Content-Location": "https://encoding.example.test/site.css" } },
    { body: png, headers: { "Content-Location": "https://encoding.example.test/logo.png" } },
  ]);

  // 8. A part whose multipart media type declares no nested fields is the caller's own multipart body, sent under the Content-Type the caller names, boundary included, and received as its bytes; a Content-Type naming no boundary is refused before anything is sent.
  const digestBody = "--in\r\nContent-Type: text/plain\r\n\r\nleaf\r\n--in--";
  const digest = await bundle.sendDigest(transport, {
    body: [
      { body: new Blob([digestBody]), contentType: "multipart/mixed; boundary=in" },
      { body: "note", contentType: "text/plain" },
      { body: new Blob([digestBody]), contentType: 'multipart/related; type="text/html"; boundary=in' },
    ],
  });
  assert.equal(digest.ok, true, JSON.stringify(digest));
  const digestBoundary = boundaryOf(wire[7].contentType, "multipart/mixed");
  assert.equal(
    wire[7].sent,
    `--${digestBoundary}\r\nContent-Type: multipart/mixed; boundary=in\r\n\r\n${digestBody}\r\n` +
      `--${digestBoundary}\r\nContent-Type: text/plain\r\n\r\nnote\r\n` +
      `--${digestBoundary}\r\nContent-Type: multipart/related; boundary=in; type="text/html"\r\n\r\n${digestBody}\r\n--${digestBoundary}--`,
  );
  assert.deepEqual(received[4], [fromLatin1(digestBody), "note", fromLatin1(digestBody)]);
  const unbounded = await bundle.sendDigest(transport, {
    body: [
      { body: new Blob([digestBody]), contentType: "multipart/mixed" },
      { body: "note", contentType: "text/plain" },
      { body: new Blob([digestBody]), contentType: 'multipart/related; type="text/html"; boundary=in' },
    ],
  });
  assert.equal(unbounded.outcome, "request-encode", JSON.stringify(unbounded));
  assert.equal(unbounded.message, "contentType must name the boundary of the multipart body it carries");
  assert.equal(received.length, 5);
  assert.equal(wire.length, 8);
} finally {
  server.close();
}
NODE
echo "ok: multipart by position round trip (generated client to generated MSW handler under setupServer)"
