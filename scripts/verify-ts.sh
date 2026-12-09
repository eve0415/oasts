#!/usr/bin/env bash
# Typecheck generated fixture output under tsc --strict.
# Usage: scripts/verify-ts.sh (needs node/pnpm; run after `cargo build`)
# Uses the workspace-pinned typescript via pnpm exec: the repo's devEngines requires pnpm
# (npm/npx hard-fail on it), and a pinned compiler keeps this gate deterministic.
set -euo pipefail
cd "$(dirname "$0")/.."
bin=target/debug/oasts
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
pnpm exec tsc -p crates/oasts-core/runtime
for f in petstore-3.0 tictactoe-3.1 petstore-3.2 rules-3.2 methods-3.2 params-3.2 security-3.2 streaming-3.2 document-3.2 encoding-3.2 multipart-stream-3.2 showcase-3.2 scalar-parts-3.0 scalar-parts-3.1 scalar-parts-3.2 petstore-2.0 petstore-equivalence-2.0 swagger2-showcase-2.0 petstore-separate-2.0; do
  cp -r "fixtures/$f" "$work/$f"
  (cd "$work/$f" && "$OLDPWD/$bin" generate)
  pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext --moduleResolution bundler "$work/$f"/generated/types/**/*.ts
  echo "tsc --strict ok: $f"
done

shopt -s globstar

# The consumer compiler-flag matrix. None of these ten flags is part of `strict`, so
# output a consumer with a stricter tsconfig cannot compile passes a `--strict`-only gate. The claim
# the artifacts make is that their output compiles in the consumer's project rather than in ours, so
# the bar is checked where every other output contract in this repo is checked: over an emitted tree.
#
# exactOptionalPropertyTypes runs off AND on. On-only would admit a shape valid only *with* the
# flag, which breaks consumers who have it off — the mirror of the hole the msw block below closes.
#
# This list is the contract. A claim made anywhere else that the gate does not check here is
# exactly the drift these rows exist to end.
#
# Args: label exact-optional file... — the files come last because a tree expands to many of them.
strict_flag_matrix() {
  local label=$1 exact_optional=$2
  shift 2
  pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext \
    --moduleResolution bundler --noUncheckedIndexedAccess --noUnusedLocals --noUnusedParameters \
    --exactOptionalPropertyTypes "$exact_optional" --noImplicitOverride \
    --noPropertyAccessFromIndexSignature --noImplicitReturns --noFallthroughCasesInSwitch \
    --allowUnusedLabels false --allowUnreachableCode false \
    "$@"
  echo "consumer flag matrix ok: $label (exactOptionalPropertyTypes=$exact_optional)"
}

# The one axis that runs BELOW the floor rather than above it. Every flag in the matrix above is an
# addition on top of `strict`; this one takes something away. `strictNullChecks` is the only setting
# that changes assignability wholesale, and a consumer with it off is still a consumer — the emitted
# runtime lands in their project and has to compile there. Nothing else in this gate ever toggles it,
# which is exactly how three guards written in a form the compiler cannot use survived: `!== undefined`
# and `??` do not remove `void` when the flag is off, so they narrow under our settings and not under
# theirs.
#
# Scoped to the emitted runtime tree, which is the surface this was found on and the one every
# consumer compiles whatever artifacts they enabled. Widening it to the whole emitted tree was
# tried and does not hold yet: a client operation module narrows a result union on its `ok`
# discriminant, which stops discriminating once the flag is off. That is a separate defect from
# the guards this axis was added for, so the axis stays where it can be held.
#
# Args: label dir...
strict_null_checks_off() {
  local label=$1
  shift
  pnpm exec tsc --strict --strictNullChecks false --noEmit --skipLibCheck false --target es2022 \
    --module esnext --moduleResolution bundler "$@"
  echo "strictNullChecks=false ok: $label"
}

# Every emitted component file must be named by some other file in the same tree. A component
# the pruner keeps but nothing imports is a disagreement between two walks: the pruner keeps any
# component a `$ref` names anywhere, so the emitter's import walk has to name the same set the
# renderer does. It did not for `allOf`, whose `$ref` members were inlined by body — the file was
# written, and the field that should have pointed at it restated its shape anonymously instead.
#
# Only sound while pruning is on: `filters.orphans: true` means the document deliberately keeps
# components no operation reaches, so those fixtures opt out.
#
# The known-orphan list below is enumerated rather than skipped by fixture so that a NEW orphan in
# any of these documents still fails. All of it is the same disagreement — pruning is
# artifact-agnostic while emission is per-artifact, so the pruner keeps a component this artifact
# never names — but the entries are five causes, not one, and two of them are consequences of
# decisions this repo made on purpose rather than defects waiting to be fixed:
#   form-composition-3.1  Forum/Text/NestedLeft*/NestedRight — urlencoded and multipart request
#                         bodies whose properties the client flattens into per-field descriptors.
#                         No value of the named type ever exists to bind an import to: the body is
#                         serialized field by field, so there is no reference site to name it at.
#   tictactoe-3.1         ErrorMessage — a `text/html` response typed `string` by classification.
#                         Naming it would assert a contract the classification does not provide.
#   multipart-response-3.0  SnippetFiles — types an unnamed `additionalProperties` catch-all, not a
#                         declared part. An index signature has no field to attach the name to, and
#                         the emitted element type is a different shape from the component's.
#   strict-flags-3.1      Manifest — a declared multipart response part. The types artifact
#                         represents a multipart response as `unknown` and says so in the emitted
#                         remark, so the part's schema is unnamed there by design; the client
#                         artifact models the parts and does name it. Not a wiring gap.
#   encoding-3.2          RevisionTag — the schema of a multipart part header.
#                         Part header values are sent and received as the raw strings on the wire, so the header is typed `string` and the component is never named.
#                         Not a wiring gap.
#   multipart-stream-3.2  Note — the item schema of a multipart/form-data part stream.
#                         The types artifact represents a streamed multipart payload as `unknown`, so the item schema is unnamed there by design; the client artifact models the parts and the validators artifact checks them with their own declaration.
#                         Not a wiring gap.
#   transform-composition-3.1  Left/Right/Required/Audited — NOT a form body; this fixture has none.
#                         A composing schema's codec inlines its `allOf` branches' conversions
#                         instead of calling the branch codecs, which orphans the branch codec
#                         modules. Deliberate: a branch codec spreads every key back, so two
#                         whole-value calls over one value revert each other. The fixture's own
#                         document says so, and exists to pin it.
# The key is fixture plus file basename, not the full tree path, so one entry covers a component
# orphaned under several of a fixture's configs — and, the cost of that, does not notice the same
# basename newly orphaned in a tree it was fine in before.
orphan_debt=(
  "form-composition-3.1/forum.ts"
  "form-composition-3.1/nestedleftbase.ts"
  "form-composition-3.1/nestedleftextra.ts"
  "form-composition-3.1/nestedright.ts"
  "form-composition-3.1/text.ts"
  "tictactoe-3.1/errormessage.ts"
  "transform-composition-3.1/audited.ts"
  "transform-composition-3.1/left.ts"
  "transform-composition-3.1/required.ts"
  "transform-composition-3.1/right.ts"
  "strict-flags-3.1/manifest.ts"
  "multipart-response-3.0/snippetfiles.ts"
  "encoding-3.2/revisiontag.ts"
  "multipart-stream-3.2/note.ts"
)

# Args: work-dir config fixture.
assert_no_orphan_components() {
  local d=$1 cfg=$2 fixture=$3
  if [[ -f "$d/$cfg" ]] && grep -qE '^[[:space:]]*orphans:[[:space:]]*true' "$d/$cfg"; then
    return 0
  fi
  # One pass over the tree collecting the file every relative import/re-export specifier
  # actually names, resolved against the importing file's own directory. Matching the
  # resolved path rather than the exported name is what makes this exact: a sibling artifact
  # declares and imports the SAME component names independently — the validators tree writes
  # its own `export interface Pet` and its operations import it — so a name-based search let
  # a validators-tree import satisfy a types-tree component. Paths cannot collide that way,
  # and a comment or property key that happens to spell a component name cannot match at all.
  local referenced source specifier
  referenced=$(grep -roE "from +['\"][^'\"]+['\"]" "$d"/generated* --include='*.ts' -H 2>/dev/null \
    | while IFS= read -r hit; do
        source=${hit%%:from *}
        specifier=${hit##*from }
        specifier=${specifier#[\'\"]}
        specifier=${specifier%[\'\"]}
        [[ $specifier == .* ]] || continue
        printf '%s\n' "$(cd "$(dirname "$source")" 2>/dev/null && realpath -m "${specifier%.js}.ts")"
      done | sort -u || true)
  local file names found=0
  while IFS= read -r file; do
    mapfile -t names < <(grep -oE '^export (interface|type|const|function|declare) [A-Za-z_$][A-Za-z0-9_$]*' \
      "$file" | awk '{print $3}' | sort -u)
    # Fail loud rather than skip. A component file with no export this recognizes means the
    # emitter grew a declaration form the extractor does not know, and silently skipping it
    # would retire the check for that shape without anyone noticing.
    if [[ ${#names[@]} -eq 0 ]]; then
      echo "verify-ts: no exported name found in $file; the orphan check cannot read it" >&2
      found=1
      continue
    fi
    if grep -qxF "$file" <<<"$referenced"; then
      continue
    fi
    if [[ " ${orphan_debt[*]} " == *" $fixture/$(basename "$file") "* ]]; then
      continue
    fi
    echo "verify-ts: generated component is import-orphaned: $file (exports: ${names[*]})" >&2
    found=1
  done < <(find "$d"/generated* -path '*/components/*.ts' 2>/dev/null | sort)
  assert_no_orphan_declarations "$d" "$fixture" || found=1
  return "$found"
}

# A file is "referenced" as soon as ONE of its exports is imported, so the check above sees nothing
# when a component file is imported for its own declaration while a second declaration beside it is
# named by nobody. That is what a request/response twin for an unused position looked like: a live
# file with a dead export inside it.
#
# Scoped to the derived names in the types tree, and deliberately not wider:
#   * the component's own declaration is contractual — every named component is exported as a public
#     declaration — and is unreferenced by construction whenever an operation reaches the component
#     through a variant instead, so requiring an importer for it would fire on nearly every root;
#   * the validators, zod, client and transform trees export their component modules as the public
#     API a consumer calls (`petValidator`, `petSchema`, `decodePet`). An export nothing else in the
#     tree imports is the normal shape of a public entry point there, not a dead declaration.
# What is left is exactly the compiler's own invention: `{Name}Request`, `{Name}Response`, and the
# wire twins composed onto them. Nothing outside the emitted tree is promised those names, so each
# one has to be named by some other file in the same tree or it is not API, it is debt.
# Empty, and worth keeping that way. Two known survivors exist in the pinned corpus rather than in
# any fixture this gate generates — `workers_multipart-script` and
# `workers_script-and-version-settings-item` in cloudflare-3.0, whose request variants no site names
# because a multipart body flattens to per-field descriptors. That is the same cause as the
# `form-composition-3.1` entries in the file-level list above, reached through
# `components/requestBodies`; entries for them here could never fire, and a debt list that cannot
# fire reads as coverage this gate does not have.
declaration_debt=()

# Args: work-dir fixture.
assert_no_orphan_declarations() {
  local d=$1 fixture=$2
  # Every (resolved target file, imported name) pair in the tree. A named-import clause this cannot
  # read becomes "nobody imports that name", which would report a live declaration as orphaned, so
  # the forms are read rather than assumed. The awk pass joins a clause that wraps across lines —
  # the emitted runtime carries those — and both quote styles are accepted, because the emitted
  # runtime uses single quotes where the generated trees use double. `|| true` keeps a tree with no
  # relative named imports from aborting the gate under `set -o pipefail`: no match is an answer.
  # One awk pass emits both halves of the comparison: an `I` row per (resolved target, imported
  # name) and an `E` row per exported declaration in a types component file. Resolving the specifier
  # inside awk keeps the two halves in one traversal and one set of rules, rather than a second
  # extraction pipeline that has to agree with the first about what an import looks like. Cost is
  # not the reason: measured against a stubbed-out check, the whole pass is ~0.5s of this gate's
  # ~84s, which is dominated by tsc.
  local -A imported=()
  local -a exports=()
  local kind target name
  while IFS=$'\t' read -r kind target name; do
    case $kind in
      I) imported["$target"$'\t'"$name"]=1 ;;
      E) exports+=("$target"$'\t'"$name") ;;
    esac
  done < <(
    find "$d"/generated* -name '*.ts' -print0 2>/dev/null \
      | xargs -0 -r awk '
          # Lexical resolution: collapse repeated separators, drop "." and resolve ".." segments.
          # `find` over a directory argument yields "//", which the import side never has, so the
          # two spellings have to be normalized or nothing ever matches.
          function normalize(p,   parts, n, i, out, k, joined) {
            gsub(/\/+/, "/", p)
            n = split(p, parts, "/")
            k = 0
            for (i = 1; i <= n; i++) {
              if (parts[i] == "" && i > 1) continue
              if (parts[i] == ".") continue
              if (parts[i] == "..") { if (k > 1) k--; continue }
              out[++k] = parts[i]
            }
            joined = out[1]
            for (i = 2; i <= k; i++) joined = joined "/" out[i]
            return joined
          }
          function dirname(p) { sub(/\/[^\/]*$/, "", p); return p }
          FNR == 1 { buf = "" }
          buf != "" { buf = buf " " $0 }
          buf == "" && /^import / { buf = $0 }
          buf != "" && buf ~ /from[ ]*[\047\042][^\047\042]*[\047\042]/ {
            clause = buf
            buf = ""
            if (clause !~ /\{/) next
            spec = clause
            sub(/^.*from[ ]*[\047\042]/, "", spec)
            sub(/[\047\042].*$/, "", spec)
            if (spec !~ /^\./) next
            sub(/\.js$/, ".ts", spec)
            names = clause
            sub(/^[^{]*\{/, "", names)
            sub(/\}.*$/, "", names)
            target = normalize(dirname(FILENAME) "/" spec)
            count = split(names, parts, ",")
            for (i = 1; i <= count; i++) {
              one = parts[i]
              # `A as B` imports A from the target — B is only the importing module local name for
              # it — and an inline `type` modifier is a modifier, not part of the name.
              sub(/[ \t]+as[ \t]+.*$/, "", one)
              gsub(/^[ \t]+|[ \t]+$/, "", one)
              sub(/^type[ \t]+/, "", one)
              if (one != "") print "I\t" target "\t" one
            }
          }
          FILENAME ~ /\/types\/components\/[^\/]*\.ts$/ &&
          /^export (interface|type) [A-Za-z_$][A-Za-z0-9_$]*/ {
            split($0, field, " ")
            print "E\t" normalize(FILENAME) "\t" field[3]
          }
        '
  )
  local entry file base lower found=0
  for entry in "${exports[@]}"; do
    file=${entry%%$'\t'*}
    name=${entry#*$'\t'}
    base=${file##*/}; base=${base%.ts}; base=${base//[^a-zA-Z0-9]/}
    lower=${name//[^a-zA-Z0-9]/}
    [[ ${lower,,} == "${base,,}" ]] && continue
    [[ -n ${imported["$file"$'\t'"$name"]:-} ]] && continue
    if [[ " ${declaration_debt[*]} " == *" $fixture/${file##*/}:$name "* ]]; then
      continue
    fi
    echo "verify-ts: generated declaration is import-orphaned: $name in $file" >&2
    found=1
  done
  return "$found"
}

# Shared body for the client and validators fixture checks: copy the fixture, strip any prior
# generated output, generate under one config and typecheck it, then regenerate into a sibling dir
# and diff to prove generation is byte-stable. The gate label and message differ per caller, so they
# are passed in; the working-dir name is the caller's to choose because later steps reopen specific
# ones by path. A 6th argument links the runtime's node_modules into the tree, which the zod rows
# need and nothing else does — only the tree tsc runs on, since `--moduleResolution bundler`
# resolves from the importing file's own tree and the repeat tree is only ever diffed.
# Args: fixture config work-dir gate-label message [link-node-modules].
generate_and_verify() {
  local f=$1 cfg=$2 d=$3 label=$4 message=$5 link=${6:-}
  cp -r "fixtures/$f" "$d"
  rm -rf "$d"/generated*
  if [[ -n "$link" ]]; then
    ln -s "$PWD/crates/oasts-core/runtime/node_modules" "$d/node_modules"
  fi
  (cd "$d" && "$OLDPWD/$bin" generate --config "$cfg")
  assert_no_orphan_components "$d" "$cfg" "$f"
  # The consumer flag matrix over every emitted tree, exactOptionalPropertyTypes off and
  # on. `--strict` alone is the bar this gate used to hold, and it is a bar no consumer compiles at:
  # none of these ten flags is part of `strict`, so output that only passes `--strict` can still be
  # uncompilable in the project it was generated into.
  for exact_optional in false true; do
    strict_flag_matrix "$message" "$exact_optional" "$d"/generated*/**/*.ts
  done
  local runtime_dir
  for runtime_dir in "$d"/generated*/runtime; do
    [[ -d $runtime_dir ]] || continue
    strict_null_checks_off "$message" "$runtime_dir"/*.ts
  done
  cp -r "fixtures/$f" "$d-repeat"
  rm -rf "$d-repeat"/generated*
  (cd "$d-repeat" && "$OLDPWD/$bin" generate --config "$cfg")
  diff -r "$d"/generated* "$d-repeat"/generated*
  echo "double-generation byte identity ok: $message"
}

generate_and_verify anchors-3.1 oasts.yaml "$work/anchors-3.1" types "anchors-3.1"
# Components named after TypeScript's global generics and after the client's own kernel imports.
# Both configs matter: the types/validators artifacts break in the module that declares the
# component, the client artifact in the operation module that imports one as a parameter type.
generate_and_verify builtin-name-shadow-3.0 oasts.yaml "$work/builtin-name-shadow-3.0" types "builtin-name-shadow-3.0"
generate_and_verify builtin-name-shadow-3.0 oasts-client.yaml "$work/client-builtin-name-shadow-3.0" client "builtin-name-shadow-3.0 (client)" link
# The handler modules type request and response bytes with `Uint8Array` beside a component of that name, and the date representation renders `Date` inside the module declaring a component named `Date`. The compile assertions read the handler tree beside the client one.
generate_and_verify builtin-name-shadow-3.0 oasts-msw.yaml "$work/msw-builtin-name-shadow-3.0" msw "builtin-name-shadow-3.0 (msw)" link
generate_and_verify builtin-name-shadow-3.0 oasts-date.yaml "$work/date-builtin-name-shadow-3.0" client "builtin-name-shadow-3.0 (date)"
ln -s "$work/msw-builtin-name-shadow-3.0/generated-msw" "$work/client-builtin-name-shadow-3.0/generated-msw"
# The composition-identity matrix: one probe pair in every shape that can carry a `$ref`. The
# 3.1 row also carries a component reached only through an `allOf`, which is the orphan the
# import walk used to leave behind; the 3.0 row exists for `nullable`, which 3.1 does not have.
generate_and_verify composition-identity-3.1 oasts.yaml "$work/composition-identity-3.1" types "composition-identity-3.1"
generate_and_verify composition-identity-3.0 oasts.yaml "$work/composition-identity-3.0" types "composition-identity-3.0"
# Each schema-fidelity compile assertion consumes all three config outputs. The shared helper keeps
# every config isolated for its own consumer matrix and repeat-generation diff; the two links then
# assemble those verified trees beside the default one without generating a fourth time.
for fidelity in schema-fidelity-3.1 schema-fidelity-3.0; do
  generate_and_verify "$fidelity" oasts.yaml "$work/$fidelity" types "$fidelity (default)"
  generate_and_verify "$fidelity" oasts-tagged.yaml "$work/$fidelity-tagged" types \
    "$fidelity (tagged)"
  generate_and_verify "$fidelity" oasts-bigint.yaml "$work/$fidelity-bigint" client \
    "$fidelity (bigint)"
  ln -s "$work/$fidelity-tagged/generated-tagged" "$work/$fidelity/generated-tagged"
  ln -s "$work/$fidelity-bigint/generated-bigint" "$work/$fidelity/generated-bigint"
  pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext \
    --moduleResolution bundler "$work/$fidelity/compile-assert/cases.ts"
  echo "compile-assert matrix ok: $fidelity"
done
# A request/response twin is emitted for a position the document uses the component at, not for
# every position its shape would split at. Every component in this fixture carries both markers, so
# shape alone would give each of them both twins. The compile assertions import the twins that
# should not exist under `@ts-expect-error`: a resurrected dead twin is not a type error by itself,
# so requiring the import to fail is the only way to assert it stayed dead.
generate_and_verify variant-position-3.1 oasts.yaml "$work/variant-position-3.1" types "variant-position-3.1"
pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext --moduleResolution bundler "$work/variant-position-3.1/compile-assert/cases.ts"
echo "compile-assert matrix ok: variant-position-3.1"
# `not` splits three ways on the types surface: provably empty renders `never` (agreeing with the
# validator that rejects every value), a `not` of nothing is a no-op, and everything in between
# keeps its sibling type and reports the narrowing it could not apply. The compile assertions are
# what pin the first case — it used to render `unknown`, which accepts every value the shipped
# validator rejects.
generate_and_verify negation-3.1 oasts.yaml "$work/negation-3.1" types "negation-3.1"
pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext --moduleResolution bundler "$work/negation-3.1/compile-assert/cases.ts"
echo "compile-assert matrix ok: negation-3.1"
# A 3.1-only keyword in a 3.0 document drops its own conjunct and keeps the representable
# siblings. The compile assertions are what pin that: a branch whose tag widened to `unknown` is
# not a type error by itself, so only narrowing the emitted union catches the regression.
generate_and_verify dialect-siblings-3.0 oasts.yaml "$work/dialect-siblings-3.0" types "dialect-siblings-3.0"
generate_and_verify dialect-siblings-3.0 oasts-client.yaml "$work/client-dialect-siblings-3.0" client "dialect-siblings-3.0 (client)"
pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext --moduleResolution bundler "$work/dialect-siblings-3.0/compile-assert/cases.ts"
echo "compile-assert matrix ok: dialect-siblings-3.0"
generate_and_verify defs-entry-3.1 oasts.yaml "$work/defs-entry-3.1" types "defs-entry-3.1"
generate_and_verify empty-enum-3.1 oasts.yaml "$work/empty-enum-3.1" types "empty-enum-3.1"
generate_and_verify document-root-ref-3.1 oasts.yaml "$work/document-root-ref-3.1" types "document-root-ref-3.1"
generate_and_verify inline-schema-names-3.0 oasts.yaml "$work/inline-schema-names-3.0" types "inline-schema-names-3.0"
generate_and_verify operation-name-shadow-3.0 oasts.yaml "$work/operation-name-shadow-3.0" types "operation-name-shadow-3.0"
generate_and_verify operation-name-shadow-3.0 oasts-client.yaml "$work/client-operation-name-shadow-3.0" client "operation-name-shadow-3.0 (client)"
generate_and_verify reserved-word-escape-3.1 oasts.yaml "$work/reserved-word-escape-3.1" types "reserved-word-escape-3.1"
generate_and_verify variant-name-shadow-3.0 oasts.yaml "$work/variant-name-shadow-3.0" types "variant-name-shadow-3.0"
generate_and_verify variant-name-shadow-3.0 oasts-client.yaml "$work/client-variant-name-shadow-3.0" client "variant-name-shadow-3.0 (client)"
generate_and_verify uninhabitable-allof-3.0 oasts.yaml "$work/uninhabitable-allof-3.0" client "uninhabitable-allof-3.0"

# deepObject carries one document per conformance mode, because the extended-only shapes (array,
# untyped) are a hard OASTS5004 under the strict default and so cannot share a document.
generate_and_verify deep-object-3.0 oasts.yaml "$work/deep-object-strict" client "deep-object-3.0 (strict)"
generate_and_verify deep-object-3.0 oasts-compat.yaml "$work/deep-object-extended" client "deep-object-3.0 (extended)"
pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext --moduleResolution bundler "$work/client-builtin-name-shadow-3.0/compile-assert/cases.ts"
echo "compile-assert matrix ok: builtin-name-shadow-3.0"
pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext --moduleResolution bundler "$work/operation-name-shadow-3.0/compile-assert/cases.ts"
echo "compile-assert matrix ok: operation-name-shadow-3.0"
pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext --moduleResolution bundler "$work/variant-name-shadow-3.0/compile-assert/cases.ts"
echo "compile-assert matrix ok: variant-name-shadow-3.0"
pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext --moduleResolution bundler "$work/uninhabitable-allof-3.0/compile-assert/cases.ts"
echo "compile-assert matrix ok: uninhabitable-allof-3.0"
for identity in composition-identity-3.1 composition-identity-3.0; do
  pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext --moduleResolution bundler "$work/$identity/compile-assert/cases.ts"
  echo "compile-assert matrix ok: $identity"
done

for f in client-showcase-3.1 petstore-3.0 petstore-3.2 rules-3.2 methods-3.2 params-3.2 security-3.2 streaming-3.2 document-3.2 encoding-3.2 multipart-stream-3.2 showcase-3.2 scalar-parts-3.0 scalar-parts-3.1 scalar-parts-3.2 tictactoe-3.1 auth-showcase-3.1 server-variables-enum-3.1 relative-server-3.1 wire-fidelity-3.1 media-classification-3.1 form-composition-3.1 multipart-response-3.0 streaming-3.1 petstore-2.0 petstore-equivalence-2.0 swagger2-showcase-2.0 petstore-separate-2.0; do
  # A fixture whose client config lives in a separate file says so on disk.
  fixture_config=oasts.yaml
  if [[ -f "fixtures/$f/oasts-client.yaml" ]]; then
    fixture_config=oasts-client.yaml
  fi
  generate_and_verify "$f" "$fixture_config" "$work/client-$f" client "$f"
done

pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext --moduleResolution bundler "$work/client-client-showcase-3.1/compile-assert/cases.ts"
echo "compile-assert matrix ok: client-showcase-3.1"
pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext --moduleResolution bundler "$work/client-rules-3.2/compile-assert/cases.ts"
echo "compile-assert matrix ok: rules-3.2"
pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext --moduleResolution bundler "$work/client-security-3.2/compile-assert/cases.ts"
echo "compile-assert matrix ok: security-3.2"
pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext --moduleResolution bundler "$work/client-swagger2-showcase-2.0/compile-assert/cases.ts"
echo "compile-assert matrix ok: swagger2-showcase-2.0"

# The date/time transform showcase, one row per representation plus the validation-bound build.
# Each row is a distinct emitted pipeline, not a re-run of the same one: the two Temporal modes
# convert at different positions from the Date mode, and the validated row is the only one where a
# request validator and a request conversion are emitted into the same function body.
for transform_config in oasts-date oasts-date-validated oasts-temporal oasts-plaindate; do
  generate_and_verify transform-showcase-3.1 "$transform_config.yaml" \
    "$work/transform-$transform_config" transform "transform-showcase-3.1 ($transform_config)"
done
generate_and_verify rules-3.2 oasts-transform.yaml "$work/rules-transform" transform "rules-3.2 (transform)"
generate_and_verify int64-transform-3.1 oasts.yaml "$work/int64-transform" transform "int64-transform-3.1"
generate_and_verify int64-transform-3.1 oasts-validated.yaml "$work/int64-transform-validated" transform "int64-transform-3.1 (validated)"
generate_and_verify int64-transform-3.1 oasts-zod.yaml "$work/int64-transform-zod" transform "int64-transform-3.1 (zod)" link
for int64_config in oasts oasts-validated; do
  generate_and_verify int64-transform-3.2 "$int64_config.yaml" "$work/int64-transform-3.2-$int64_config" transform "int64-transform-3.2 ($int64_config)"
done
generate_and_verify int64-transform-3.2 oasts-zod.yaml "$work/int64-transform-3.2-zod" transform "int64-transform-3.2 (zod)" link

# The `allOf` merges whose branches name a converting component. Only tsc over the emitted tree
# decides these: both surfaces of a merged object have to assign, and a merge that writes one key
# twice widens it to `Date | string`, which no assertion over the emitted string would catch.
for composition_config in oasts-date oasts-temporal; do
  generate_and_verify transform-composition-3.1 "$composition_config.yaml" \
    "$work/composition-$composition_config" transform \
    "transform-composition-3.1 ($composition_config)"
done

pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext --moduleResolution bundler "$work/client-auth-showcase-3.1/compile-assert/cases.ts"
echo "compile-assert matrix ok: auth-showcase-3.1"

pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext --moduleResolution bundler "$work/client-server-variables-enum-3.1/compile-assert/cases.ts"
echo "compile-assert matrix ok: server-variables-enum-3.1"

pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext --moduleResolution bundler "$work/client-relative-server-3.1/compile-assert/cases.ts"
echo "compile-assert matrix ok: relative-server-3.1"

pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext --moduleResolution bundler "$work/client-media-classification-3.1/compile-assert/cases.ts"
echo "compile-assert matrix ok: media-classification-3.1"

pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext --moduleResolution bundler "$work/client-form-composition-3.1/compile-assert/cases.ts"
echo "compile-assert matrix ok: form-composition-3.1"

pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext --moduleResolution bundler "$work/client-multipart-response-3.0/compile-assert/cases.ts"
echo "compile-assert matrix ok: multipart-response-3.0"

# Webhooks showcase carries two configs. Run each with double-generation byte-identity: the
# types-only config proves webhooks/callbacks emit in a client-free artifact; the client config
# proves the same webhook/callback types coexist with the client and its typed response headers.
# The compile-assert reads the client output, which carries both the types and the client.
generate_and_verify webhooks-showcase-3.1 oasts.yaml "$work/webhooks-showcase-types" types "webhooks-showcase-3.1 (types)"
generate_and_verify webhooks-showcase-3.1 oasts-client.yaml "$work/webhooks-showcase-client" client "webhooks-showcase-3.1 (client)"
pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext --moduleResolution bundler "$work/webhooks-showcase-client/compile-assert/cases.ts"
echo "compile-assert matrix ok: webhooks-showcase-3.1"

# Validators fixtures: one fixture can carry several configs, so these run as explicit
# (fixture, config) pairs instead of joining the one-config-per-fixture client loop above.
validators_runs=(
  "media-validation-3.1 oasts.yaml"
  "validators-showcase-3.1 oasts.yaml"
  "validators-showcase-3.1 oasts-client.yaml"
  "validators-readonly-3.1 oasts.yaml"
  "validators-conjunction-ref-3.1 oasts.yaml"
  "validators-cfa-limit-3.1 oasts.yaml"
  "validators-identical-delegate-3.1 oasts.yaml"
  "variant-name-shadow-3.0 oasts.yaml"
  "petstore-3.0 oasts-validators.yaml"
  "petstore-3.2 oasts-validators.yaml"
  "webhooks-showcase-3.1 oasts-validators.yaml"
)
for run in "${validators_runs[@]}"; do
  f=${run% *}
  cfg=${run#* }
  generate_and_verify "$f" "$cfg" "$work/validators-$f-${cfg%.yaml}" validators "$f ($cfg)"
done

pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext --moduleResolution bundler "$work/validators-validators-showcase-3.1-oasts/compile-assert/cases.ts"
echo "compile-assert matrix ok: validators-showcase-3.1"

pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext --moduleResolution bundler "$work/validators-validators-readonly-3.1-oasts/compile-assert/cases.ts"
echo "compile-assert matrix ok: validators-readonly-3.1"

# Runs one conformance runner and fails unless every test it registered ran and passed.
# A zero exit from `node --test` cannot tell a full run from one that checked nothing: it exits 0 when its arguments match no file, a runner whose generated root is missing registers one skipped test, and a file that reports no test of its own (it registered none, or its process exited before reporting) shows up as one passing test named after the file.
#
# Args: slug message runner — the environment pointing the runner at its trees comes as prefix assignments on the call, which bash exports to the node process.
run_conformance() {
  local slug=$1 message=$2 runner=$3
  local tap="$work/conformance-$slug.tap" tests pass
  node --test --test-reporter=spec --test-reporter-destination=stdout \
    --test-reporter=tap --test-reporter-destination="$tap" "$runner"
  tests=$(awk '/^# tests [0-9]+$/ { n = $3 } END { print n + 0 }' "$tap")
  pass=$(awk '/^# pass [0-9]+$/ { n = $3 } END { print n + 0 }' "$tap")
  if ((tests == 0 || pass != tests)); then
    echo "verify-ts: $message passed $pass of $tests registered tests; every registered test has to run and pass" >&2
    exit 1
  fi
  if grep -qxF "# Subtest: $runner" "$tap"; then
    echo "verify-ts: $message reported no test of its own; $runner registered none or exited before reporting" >&2
    exit 1
  fi
  echo "$message ok ($pass tests)"
}

OASTS_VALIDATORS_GENERATED_ROOT="$work/validators-validators-showcase-3.1-oasts/generated" \
  run_conformance validators-showcase "validators conformance: validators-showcase-3.1" \
  crates/oasts-core/runtime/test-conformance/runner.ts

# The showcase schemas carry no readOnly/writeOnly, so its vectors never execute the
# request/response position-variant validators. Run the same harness against validators-readonly-3.1
# with the readonly vector set to exercise them (the request variant accepting a body that the
# neutral validator rejects is the exact bug this guards).
OASTS_VALIDATORS_GENERATED_ROOT="$work/validators-validators-readonly-3.1-oasts/generated" \
  OASTS_VALIDATORS_CONFORMANCE_FIXTURE=readonly \
  run_conformance validators-readonly "validators conformance: validators-readonly-3.1" \
  crates/oasts-core/runtime/test-conformance/runner.ts

OASTS_VALIDATORS_GENERATED_ROOT="$work/validators-webhooks-showcase-3.1-oasts-validators/generated-validators" \
  OASTS_VALIDATORS_CONFORMANCE_FIXTURE=webhooks \
  run_conformance validators-webhooks "validators conformance: webhooks-showcase-3.1" \
  crates/oasts-core/runtime/test-conformance/runner.ts

# Zod rows go through the shared helper like everything else, with the node_modules link turned on:
# emitted zod schemas import `zod`, both tsc and node need to resolve it, and the package lives in
# the runtime workspace rather than the repo root.
#
# What each row buys:
#   - zod / zod-mini: the same document under both flavors. Mini's emitted schemas import a
#     different entry point and spell catchall and the cycle annotation differently, then satisfy
#     the SAME frozen vectors classic does — running the vectors twice rather than writing a second
#     set is the point, since a mini-specific expectation file could absorb a real divergence.
#   - the two client rows: the client bound to the zod engine under each flavor. Emitted client
#     bytes differ from the generated-engine build only in the two import lines per operation
#     module, so this proves the binding is a directory swap and nothing else, and that the flavor
#     and the binding compose — the client emitter picks the artifact by directory and never names
#     an entry point.
#   - petstore under mini: the showcase has no response headers, so its output never reaches the
#     one emission site whose type identity is flavor-sensitive — the response-header schema, which
#     renders as `z.custom<T>()`, `ZodCustom` under classic and `ZodMiniCustom` under mini.
#   - petstore-3.2 under both flavors: a 3.2 document through the zod artifact.
zod_runs=(
  "validators-showcase-3.1 oasts-zod.yaml zod-showcase"
  "validators-showcase-3.1 oasts-zod-mini.yaml zod-showcase-mini"
  "validators-showcase-3.1 oasts-zod-client.yaml zod-showcase-client"
  "validators-showcase-3.1 oasts-zod-mini-client.yaml zod-showcase-mini-client"
  "petstore-3.0 oasts-zod-mini.yaml zod-petstore-mini"
  "petstore-3.2 oasts-zod.yaml zod-petstore-3.2"
  "petstore-3.2 oasts-zod-mini.yaml zod-petstore-3.2-mini"
)
for run in "${zod_runs[@]}"; do
  read -r fixture config dir <<<"$run"
  generate_and_verify "$fixture" "$config" "$work/$dir" zod "$fixture ($config)" link
done

# The msw artifact. Emitted handlers import `msw` bare, so this row needs the node_modules link the
# zod rows use. The compile-assert runs TWICE, with exactOptionalPropertyTypes off and then on:
# the no-payload responder guard has to reject `body: undefined` under both, and an optional `never`
# still admits undefined when the flag is off, so a single run would certify only half the contract.
generate_and_verify msw-showcase-3.1 oasts-msw.yaml "$work/msw-showcase" msw "msw-showcase-3.1" link
# A media entry with no schema, or one admitting every instance, still has to produce a body type
# MSW accepts. This is the shape real vendor documents hit and the showcase does not.
generate_and_verify msw-unconstrained-body-3.1 oasts-msw.yaml "$work/msw-unconstrained" msw \
  "msw-unconstrained-body-3.1" link
generate_and_verify msw-enum-parameters-3.1 oasts-msw.yaml "$work/msw-enum-parameters" msw \
  "msw-enum-parameters-3.1" link
generate_and_verify msw-openapi-msw-3.1 oasts-msw.yaml "$work/msw-openapi-msw" msw \
  "msw-openapi-msw-3.1" link
# The response surface under a date/time transform. The request surface is refused by name
# (OASTS6203/OASTS6204), so this document declares responses only: the handler declares the
# application type and `JSON.stringify` produces the wire the client's codecs parse.
generate_and_verify transform-msw-3.1 oasts-msw.yaml "$work/transform-msw" msw \
  "transform-msw-3.1" link
# Declared response headers a resolver supplies, typed by the way the client reads each back, beside the client and validators that read them.
generate_and_verify msw-response-headers-3.1 oasts-msw.yaml "$work/msw-response-headers" msw \
  "msw-response-headers-3.1" link
# The same streaming document under a date/time representation. It is the only row where streaming
# and the conversion layer are crossed, which is where an event payload rendered on the wrong
# surface shows up — as a result type the emitted module cannot satisfy.
generate_and_verify streaming-3.1 oasts-transform.yaml "$work/streaming-transform" transform \
  "streaming-3.1 (date)"
# Both per-event halves at once. They are independent switches, so this is the only row where one
# per-event wrapper both validates and converts — and the only one that typechecks a validator call
# against the wire type the codec then consumes.
generate_and_verify streaming-3.1 oasts-transform-validated.yaml "$work/streaming-transform-validated" \
  transform "streaming-3.1 (date, validated)"
# Streaming responses reach a resolver as a byte stream it framed itself; the two streaming request
# bodies are skipped, and this row is what proves the skip leaves the rest of the tree compiling.
generate_and_verify streaming-3.1 oasts-msw.yaml "$work/streaming-msw" msw "streaming-3.1" link
generate_and_verify petstore-3.2 oasts-msw.yaml "$work/petstore-3.2-msw" msw "petstore-3.2 (msw)" link
generate_and_verify rules-3.2 oasts-msw.yaml "$work/rules-3.2-msw" msw "rules-3.2 (msw)" link
# QUERY and additionalOperations handlers match through MSW's HttpHandler with a method string rather than an `http` factory, which is the one path the rows above never take.
generate_and_verify methods-3.2 oasts-msw.yaml "$work/methods-msw" msw "methods-3.2" link
# An OpenAPI 3.2 querystring projects from the whole query string and a `style: cookie` array from the raw Cookie header, which no row above exercises.
generate_and_verify params-3.2 oasts-msw.yaml "$work/params-msw" msw "params-3.2" link
# OpenAPI 3.2 sequential bodies: a resolver returns items the kernel frames, and receives a JSON Lines request body as decoded items, which no row above exercises.
generate_and_verify streaming-3.2 oasts-msw.yaml "$work/streaming-3.2-msw" msw "streaming-3.2" link
# The same document under a date/time representation: a text-data event's resolver supplies the component's wire twin, which only a converting representation declares.
generate_and_verify streaming-3.2 oasts-msw-date.yaml "$work/streaming-3.2-msw-date" msw "streaming-3.2 (date)" link
# OpenAPI 3.2 multipart bodies ordered by position: a resolver receives the parts as a tuple, nested and array-modelled form data included, which no row above exercises.
generate_and_verify encoding-3.2 oasts-msw.yaml "$work/encoding-3.2-msw" msw "encoding-3.2" link
# OpenAPI 3.2 multipart streamed by itemSchema: a resolver receives a streamed request body as an async iterable of parts and answers a streamed response with parts the kernel frames, which no row above exercises.
generate_and_verify multipart-stream-3.2 oasts-msw.yaml "$work/multipart-stream-3.2-msw" msw "multipart-stream-3.2" link
# The OpenAPI 3.2 showcase: the constructs the targeted 3.2 fixtures each take alone, side by side in one document, so a handler module that imports for several of them at once still compiles.
generate_and_verify showcase-3.2 oasts-msw.yaml "$work/showcase-3.2-msw" msw "showcase-3.2" link
# Integer, number and boolean multipart parts by name in OpenAPI 3.0 and 3.1, and by position and streamed in 3.2: a resolver receives them as numbers and booleans.
for f in scalar-parts-3.0 scalar-parts-3.1 scalar-parts-3.2; do
  generate_and_verify "$f" oasts-msw.yaml "$work/$f-msw" msw "$f" link
done
# int64 values under the bigint representation, which a handler converts in its own direction: a request body, item or part decoded and a response encoded through codecs of its own, a parameter read from its digits, and a component's read-only and write-only twins.
generate_and_verify int64-transform-3.1 oasts-msw.yaml "$work/int64-transform-msw" msw "int64-transform-3.1 (msw)" link
generate_and_verify int64-transform-3.2 oasts-msw.yaml "$work/int64-transform-3.2-msw" msw "int64-transform-3.2 (msw)" link

# The tanstack artifact. Descriptors import no TanStack package, so unlike the msw and zod rows this
# one needs no node_modules link — if it ever does, something started depending on a peer.
generate_and_verify tanstack-showcase-3.1 oasts-tanstack.yaml "$work/tanstack-showcase" tanstack \
  "tanstack-showcase-3.1"
# Every streaming operation is skipped here, so this row is the proof that the skip leaves a
# module set that still resolves rather than a descriptor index naming files that were never written.
generate_and_verify streaming-3.1 oasts-tanstack.yaml "$work/streaming-tanstack" tanstack \
  "streaming-3.1"
generate_and_verify petstore-3.2 oasts-tanstack.yaml "$work/petstore-3.2-tanstack" tanstack \
  "petstore-3.2 (tanstack)"
# The same document under a non-string date/time representation. A query key must hold wire values,
# so the descriptor encodes before it keys — and so must the invalidation list, or a mutation would
# name an entity key holding an application value that no query ever stored.
generate_and_verify tanstack-showcase-3.1 oasts-tanstack-date.yaml "$work/tanstack-showcase-date" \
  tanstack "tanstack-showcase-3.1 (date)"
pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext \
  --moduleResolution bundler "$work/tanstack-showcase/compile-assert/cases.ts"
echo "compile-assert matrix ok: tanstack-showcase-3.1"
# QUERY is the one read whose input travels in the body, so its key is the only one that appends a method element; custom methods stay mutations.
generate_and_verify methods-3.2 oasts-tanstack.yaml "$work/methods-tanstack" tanstack "methods-3.2"
# The methods compile-assert reads the client, msw and tanstack trees together, so all three are generated beside it in the msw row's directory, which already carries the node_modules link.
(cd "$work/methods-msw" && "$OLDPWD/$bin" generate --config oasts.yaml \
  && "$OLDPWD/$bin" generate --config oasts-tanstack.yaml)
pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext \
  --moduleResolution bundler "$work/methods-msw/compile-assert/cases.ts"
echo "compile-assert matrix ok: methods-3.2"
# A querystring value is part of a read's key, after the query section.
generate_and_verify params-3.2 oasts-tanstack.yaml "$work/params-tanstack" tanstack "params-3.2"
# The params compile-assert reads the client, msw and tanstack trees together, so all three are generated beside it in the msw row's directory, which already carries the node_modules link.
(cd "$work/params-msw" && "$OLDPWD/$bin" generate --config oasts.yaml \
  && "$OLDPWD/$bin" generate --config oasts-tanstack.yaml)
pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext \
  --moduleResolution bundler "$work/params-msw/compile-assert/cases.ts"
echo "compile-assert matrix ok: params-3.2"
# Every OpenAPI 3.2 sequential operation is skipped, as every OpenAPI 3.0/3.1 streaming one is.
generate_and_verify streaming-3.2 oasts-tanstack.yaml "$work/streaming-3.2-tanstack" tanstack "streaming-3.2"
# The streaming compile-assert reads the client and both msw trees together, so they are generated beside it in the msw row's directory, which already carries the node_modules link.
(cd "$work/streaming-3.2-msw" && "$OLDPWD/$bin" generate --config oasts.yaml \
  && "$OLDPWD/$bin" generate --config oasts-msw-date.yaml)
pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext \
  --moduleResolution bundler "$work/streaming-3.2-msw/compile-assert/cases.ts"
echo "compile-assert matrix ok: streaming-3.2"
# Multipart responses ordered by position reach their query descriptors through the client, which decodes them.
generate_and_verify encoding-3.2 oasts-tanstack.yaml "$work/encoding-3.2-tanstack" tanstack "encoding-3.2"
# The encoding compile-assert reads the client, msw and tanstack trees together, so the client and tanstack trees are generated beside it in the msw row's directory, which already carries the node_modules link.
(cd "$work/encoding-3.2-msw" && "$OLDPWD/$bin" generate --config oasts.yaml \
  && "$OLDPWD/$bin" generate --config oasts-tanstack.yaml)
pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext \
  --moduleResolution bundler "$work/encoding-3.2-msw/compile-assert/cases.ts"
echo "compile-assert matrix ok: encoding-3.2"
# Every operation of the multipart stream document streams its request body or its response, so every one is skipped, as every other stream is.
generate_and_verify multipart-stream-3.2 oasts-tanstack.yaml "$work/multipart-stream-3.2-tanstack" tanstack "multipart-stream-3.2"
# The multipart stream compile-assert reads the client and msw trees together, so the client tree is generated beside it in the msw row's directory, which already carries the node_modules link.
(cd "$work/multipart-stream-3.2-msw" && "$OLDPWD/$bin" generate --config oasts.yaml)
pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext \
  --moduleResolution bundler "$work/multipart-stream-3.2-msw/compile-assert/cases.ts"
echo "compile-assert matrix ok: multipart-stream-3.2"
# The showcase's QUERY keys its querystring and body together, and its streaming operations are skipped as every other stream is.
generate_and_verify showcase-3.2 oasts-tanstack.yaml "$work/showcase-3.2-tanstack" tanstack "showcase-3.2"
# The showcase compile-assert reads the client, msw and tanstack trees together, so all three are generated beside it in the msw row's directory, which already carries the node_modules link.
(cd "$work/showcase-3.2-msw" && "$OLDPWD/$bin" generate --config oasts.yaml \
  && "$OLDPWD/$bin" generate --config oasts-tanstack.yaml)
pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext \
  --moduleResolution bundler "$work/showcase-3.2-msw/compile-assert/cases.ts"
echo "compile-assert matrix ok: showcase-3.2"

# Colliding path segments generate, end to end. The unit tests pin the allocated names; these pin
# that the whole tree still compiles with them, and that the compile-assert matrix agrees on which
# path got which key.
generate_and_verify tanstack-segment-collision-3.1 oasts-tanstack.yaml "$work/tanstack-collision" \
  tanstack "tanstack-segment-collision-3.1"
generate_and_verify tanstack-key-disambiguation-3.1 oasts-tanstack.yaml "$work/tanstack-disambiguation" \
  tanstack "tanstack-key-disambiguation-3.1"
pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext \
  --moduleResolution bundler "$work/tanstack-disambiguation/compile-assert/cases.ts"
echo "compile-assert matrix ok: tanstack-key-disambiguation-3.1"

# A run that renamed a binding without saying so would emit exactly the same tree, so the only
# thing that catches it is asserting the warning itself. The flat arm is the one to assert: it is
# the arm that has to name the other path and the entry that pins this one.
(cd "$work/tanstack-disambiguation" && "$OLDPWD/$bin" generate --config oasts-tanstack.yaml) \
  >"$work/tanstack-disambiguation.log" 2>&1
grep -q 'warning\[OASTS6304\]' "$work/tanstack-disambiguation.log" \
  || { echo "verify-ts: a renamed key binding was not reported" >&2; exit 1; }
grep -q "is already bound by path '/foo/bar'" "$work/tanstack-disambiguation.log" \
  || { echo "verify-ts: the rename warning did not name the path that kept the name" >&2; exit 1; }
grep -q 'pin it with `naming.overrides.pathSegments' "$work/tanstack-disambiguation.log" \
  || { echo "verify-ts: the rename warning named no way to pin the name" >&2; exit 1; }
echo "renamed key bindings are reported: tanstack-key-disambiguation-3.1"

# What no amount of renaming reaches: two declared paths whose key elements are identical, and a
# segment whose text yields no identifier to rename. Asserted on exit code rather than only in unit
# tests, because a gate that never runs the frozen document would let it rot.
cp -r fixtures/tanstack-key-refusal-3.1 "$work/tanstack-refusal"
if (cd "$work/tanstack-refusal" && "$OLDPWD/$bin" generate --config oasts-tanstack.yaml) \
  >"$work/tanstack-refusal.log" 2>&1; then
  echo "verify-ts: the unnameable key document generated instead of failing" >&2
  exit 1
fi
grep -q 'produce the same query key' "$work/tanstack-refusal.log" \
  || { echo "verify-ts: two paths reducing to one key were not reported" >&2; exit 1; }
grep -q 'is not a usable name' "$work/tanstack-refusal.log" \
  || { echo "verify-ts: the unnameable segment was not reported" >&2; exit 1; }
grep -q 'naming.overrides.pathSegments' "$work/tanstack-refusal.log" \
  || { echo "verify-ts: the unnameable segment named no resolution" >&2; exit 1; }
# Exactly those two. The document also declares a colliding pair, which is named apart rather than
# refused — so a count of three is a run that has stopped telling a name apart from a key.
refusals=$(grep -c 'error\[OASTS6302\]' "$work/tanstack-refusal.log" || true)
[[ "$refusals" == 2 ]] \
  || { echo "verify-ts: expected 2 key-factory refusals, got $refusals" >&2; exit 1; }
grep -q 'warning\[OASTS6304\].*fooBar2' "$work/tanstack-refusal.log" \
  || { echo "verify-ts: the colliding pair was not named apart" >&2; exit 1; }
echo "key-factory residue refused, and only it: tanstack-key-refusal-3.1"

generate_and_verify tanstack-segment-override-3.1 oasts-tanstack.yaml "$work/tanstack-override" \
  tanstack "tanstack-segment-override-3.1"
(cd "$work/tanstack-override" && "$OLDPWD/$bin" generate --config oasts-tanstack.yaml) \
  >"$work/tanstack-override.log" 2>&1
grep -q 'OASTS6303' "$work/tanstack-override.log" \
  || { echo "verify-ts: an unmatched pathSegments override did not warn" >&2; exit 1; }
echo "segment override resolves the collision and warns on an unmatched key"

# Configured artifact directories, nested. Everything above runs at the default one-segment layout,
# where a hardcoded `../` count and a real relative-path computation are indistinguishable — these
# two rows are the ones that tell them apart. The tanstack showcase relocates the whole
# cross-artifact graph at once (types, client, codecs, tanstack, validators, zod and the runtime);
# the msw showcase covers the two depths msw imports the types artifact from. tsc resolving the
# emitted tree is the proof: every specifier is computed from where its file actually landed.
generate_and_verify tanstack-showcase-3.1 oasts-directories.yaml "$work/directories-tanstack" \
  directories "tanstack-showcase-3.1 (relocated artifacts)" link
generate_and_verify msw-showcase-3.1 oasts-directories.yaml "$work/directories-msw" \
  directories "msw-showcase-3.1 (relocated artifacts)" link

# The frozen key vectors, against both representations at once: the pairing is the point, since the
# transform vectors assert that an application value in and a wire string out land on the same
# cache entry the string-mode run produced.
OASTS_TANSTACK_GENERATED_ROOT="$work/tanstack-showcase/generated-tanstack" \
  OASTS_TANSTACK_DATE_GENERATED_ROOT="$work/tanstack-showcase-date/generated-tanstack-date" \
  run_conformance tanstack-keys "tanstack key vectors: tanstack-showcase-3.1" \
  crates/oasts-core/runtime/test-conformance/tanstack-keys-runner.ts

OASTS_TANSTACK_GENERATED_ROOT="$work/tanstack-showcase/generated-tanstack" \
  node --test crates/oasts-core/runtime/test-e2e/tanstack.test.ts
echo "tanstack descriptors drive a real query client ok: tanstack-showcase-3.1"

# Both the compile-assert AND the emitted tree are typechecked under exactOptionalPropertyTypes off
# and on. The compile-assert needs it because the no-payload responder guard has to reject
# `body: undefined` either way. The emitted tree needs it because a consumer may well have the flag
# on, and a projected parameter group that is only valid with it off would not compile for them —
# `generate_and_verify` alone runs with it off and would never notice.
for exact_optional in false true; do
  pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext \
    --moduleResolution bundler --exactOptionalPropertyTypes "$exact_optional" \
    "$work/msw-showcase/compile-assert/cases.ts"
  echo "compile-assert matrix ok: msw-showcase-3.1 (exactOptionalPropertyTypes=$exact_optional)"
  pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext \
    --moduleResolution bundler --exactOptionalPropertyTypes "$exact_optional" \
    "$work/msw-enum-parameters/compile-assert/cases.ts"
  echo "compile-assert matrix ok: msw-enum-parameters-3.1 (exactOptionalPropertyTypes=$exact_optional)"
  pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext \
    --moduleResolution bundler --exactOptionalPropertyTypes "$exact_optional" \
    --noUnusedLocals --noUnusedParameters \
    "$work/msw-openapi-msw/compile-assert/cases.ts"
  echo "compile-assert matrix ok: msw-openapi-msw-3.1 (exactOptionalPropertyTypes=$exact_optional)"
  pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext \
    --moduleResolution bundler --exactOptionalPropertyTypes "$exact_optional" \
    "$work/msw-response-headers/compile-assert/cases.ts"
  echo "compile-assert matrix ok: msw-response-headers-3.1 (exactOptionalPropertyTypes=$exact_optional)"
  for tree in msw-showcase msw-unconstrained msw-enum-parameters msw-openapi-msw msw-response-headers; do
    pnpm exec tsc --strict --noEmit --skipLibCheck false --target es2022 --module esnext \
      --moduleResolution bundler --exactOptionalPropertyTypes "$exact_optional" \
      --noUnusedLocals --noUnusedParameters \
      "$work/$tree"/generated-msw/**/*.ts
    echo "emitted tree ok: $tree (exactOptionalPropertyTypes=$exact_optional)"
  done
done

# An assertion about coverage rather than a run, so it sits outside the loop: if petstore ever stops
# emitting a response-header schema, the row above silently stops testing what it is there for.
grep -rq 'z.custom<' "$work/zod-petstore-mini/generated-zod-mini/zod/operations" \
  || { echo "verify-ts: petstore mini output no longer covers the response-header schema" >&2; exit 1; }

# The zod artifact's own vectors, plus the dual-engine suite. Both roots come from the same showcase
# document under two configs, which is what makes the pairwise verdict/value comparison meaningful:
# the engines are compared against each other, not each against its own expectations.
for flavor in zod-showcase/generated-zod zod-showcase-mini/generated-zod-mini; do
  OASTS_ZOD_GENERATED_ROOT="$work/$flavor" \
    OASTS_VALIDATORS_GENERATED_ROOT="$work/validators-validators-showcase-3.1-oasts/generated" \
    run_conformance "${flavor%%/*}" "zod + dual-engine conformance: validators-showcase-3.1 ($flavor)" \
    crates/oasts-core/runtime/test-conformance/zod-runner.ts
done

# The two fixtures authored for the flag matrix. strict-flags-3.1 carries one document under every
# artifact; unused-helper-regions-3.1 is the counter-case, a client selecting none of the
# label/matrix/delimited-object/content helpers — the only shape that can see a helper the emitter
# cannot strip, because those are unused exactly when nothing selects them.
strict_flag_runs=(
  "strict-flags-3.1 oasts.yaml strict-flags-types"
  "strict-flags-3.1 oasts-client.yaml strict-flags-client"
  "strict-flags-3.1 oasts-zod.yaml strict-flags-zod"
  "strict-flags-3.1 oasts-zod-mini.yaml strict-flags-zod-mini"
  "strict-flags-3.1 oasts-msw.yaml strict-flags-msw"
  "strict-flags-3.1 oasts-tanstack.yaml strict-flags-tanstack"
  "strict-flags-3.1 oasts-transform.yaml strict-flags-transform"
  "unused-helper-regions-3.1 oasts.yaml unused-helper-regions"
)
for run in "${strict_flag_runs[@]}"; do
  read -r fixture config dir <<<"$run"
  generate_and_verify "$fixture" "$config" "$work/$dir" strict-flags "$fixture ($config)" link
done

# The compile-assert reads the client tree. It is the only thing that can decide the emitted
# `CallArgs` scheme parameter question: the alias is consumed by `Transport<S>`-typed call sites,
# the orThrow companion and the aggregate, none of which an assertion over emitted text can reach.
for exact_optional in false true; do
  strict_flag_matrix "strict-flags-3.1 compile-assert" "$exact_optional" \
    "$work/strict-flags-client/compile-assert/cases.ts"
done

# Filtering: every scenario config generates a distinct tree, and each is held to the same
# consumer flag matrix and double-generation byte identity as everything else. The compile-assert
# reads the default tree, where the only filter excludes the `/admin/` path prefix.
filters_runs=(
  "filters-showcase-3.1 oasts.yaml filters-showcase"
  "filters-showcase-3.1 oasts-tags.yaml filters-showcase-tags"
  "filters-showcase-3.1 oasts-orphans-kept.yaml filters-showcase-orphans-kept"
  "filters-showcase-3.1 oasts-deprecated.yaml filters-showcase-deprecated"
)
for run in "${filters_runs[@]}"; do
  read -r fixture config dir <<<"$run"
  generate_and_verify "$fixture" "$config" "$work/$dir" filters "$fixture ($config)"
done

for exact_optional in false true; do
  strict_flag_matrix "filters-showcase-3.1 compile-assert" "$exact_optional" \
    "$work/filters-showcase/compile-assert/cases.ts"
done

node --test crates/oasts-core/runtime/test-e2e/index.js
# Separate process on purpose; test-e2e/streaming-index.js says why.
node --test crates/oasts-core/runtime/test-e2e/streaming-index.js
