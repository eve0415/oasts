//! An OpenAPI 3.2 document compiles exactly as the same document declared 3.1 does, except where a 3.2 rule is meant to change the output.
//!
//! Line coverage cannot see a comparison that sends 3.2 down a 3.0 branch: the branch still runs, just for the wrong document. Recompiling every committed 3.1 fixture with its root `openapi` rewritten to `3.2.0` and diffing the result against the untouched run is what does.
//!
//! Where a 3.2 rule is meant to change the output, `fixtures/rules-3.2` shows the change through the same public pipeline: the parameter descriptors `allowReserved` now reaches on path and cookie parameters, and the multipart response plan its Encoding Objects now shape.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use oasts_core::config::load_config;
use oasts_core::diag::{Diagnostic, DiagnosticSink, Severity};
use oasts_core::emit::source_digest;
use oasts_core::inputs::InputRecorder;
use oasts_core::loader::load_graph;
use oasts_core::pipeline::compile;
use oasts_core::source::FetcherHandle;
use tempfile::TempDir;

mod common;

use common::workspace_root;

/// Outputs a 3.2 rule changes on purpose, as `(fixture, key)`. A key is `<config file>/<spec>/<output path>`, or `<config file>/<spec>/<diagnostics>` for the diagnostic list, where `<spec>` is empty for a single-spec config.
const EXPECTED_DIFFERENCES: &[(&str, &str)] = &[
    // OASTS2118 warns on every object SSE `schema`, which in 3.2 describes the whole stream as an array.
    ("streaming-3.1", "oasts-msw.yaml//<diagnostics>"),
    // each SSE response body is untyped text-data events the kernel frames (`sse-text`) or pre-framed bytes.
    (
        "streaming-3.1",
        "oasts-msw.yaml//msw/handlers/drainticks.ts",
    ),
    // each SSE response body is untyped text-data events the kernel frames (`sse-text`) or pre-framed bytes.
    (
        "streaming-3.1",
        "oasts-msw.yaml//msw/handlers/probeticks.ts",
    ),
    // each SSE response body is untyped text-data events the kernel frames (`sse-text`) or pre-framed bytes.
    (
        "streaming-3.1",
        "oasts-msw.yaml//msw/handlers/readreport.ts",
    ),
    // each SSE response body is untyped text-data events the kernel frames (`sse-text`) or pre-framed bytes.
    (
        "streaming-3.1",
        "oasts-msw.yaml//msw/handlers/watchguardedticks.ts",
    ),
    // each SSE response body is untyped text-data events the kernel frames (`sse-text`) or pre-framed bytes.
    (
        "streaming-3.1",
        "oasts-msw.yaml//msw/handlers/watchranged.ts",
    ),
    // each SSE response body is untyped text-data events the kernel frames (`sse-text`) or pre-framed bytes.
    (
        "streaming-3.1",
        "oasts-msw.yaml//msw/handlers/watchticks.ts",
    ),
    // each SSE response body is untyped text-data events the kernel frames (`sse-text`) or pre-framed bytes.
    ("streaming-3.1", "oasts-msw.yaml//msw/paths.ts"),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "streaming-3.1",
        "oasts-msw.yaml//types/operations/drainticks.ts",
    ),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "streaming-3.1",
        "oasts-msw.yaml//types/operations/probeticks.ts",
    ),
    // the event-stream request body takes untyped text-data events as well as bytes.
    (
        "streaming-3.1",
        "oasts-msw.yaml//types/operations/publishticks.ts",
    ),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "streaming-3.1",
        "oasts-msw.yaml//types/operations/readreport.ts",
    ),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "streaming-3.1",
        "oasts-msw.yaml//types/operations/watchguardedticks.ts",
    ),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "streaming-3.1",
        "oasts-msw.yaml//types/operations/watchranged.ts",
    ),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "streaming-3.1",
        "oasts-msw.yaml//types/operations/watchticks.ts",
    ),
    // the event-stream request body frames iterable text-data events with `iterableBody` and `encodeSseTextEvents`.
    (
        "streaming-3.1",
        "oasts-tanstack.yaml//client/operations/publisheither.ts",
    ),
    // the event-stream request body frames iterable text-data events with `iterableBody` and `encodeSseTextEvents`.
    (
        "streaming-3.1",
        "oasts-tanstack.yaml//client/operations/publishticks.ts",
    ),
    // each SSE branch decodes untyped text-data events (`data: "text"`) with no per-event codec.
    (
        "streaming-3.1",
        "oasts-tanstack.yaml//client/operations/readreport.ts",
    ),
    // each SSE branch decodes untyped text-data events (`data: "text"`) with no per-event codec.
    (
        "streaming-3.1",
        "oasts-tanstack.yaml//client/operations/watchguardedticks.ts",
    ),
    // each SSE branch decodes untyped text-data events (`data: "text"`) with no per-event codec.
    (
        "streaming-3.1",
        "oasts-tanstack.yaml//client/operations/watchranged.ts",
    ),
    // each SSE branch decodes untyped text-data events (`data: "text"`) with no per-event codec.
    (
        "streaming-3.1",
        "oasts-tanstack.yaml//client/operations/watchticks.ts",
    ),
    // OASTS2118 warns on every object SSE `schema`, which in 3.2 describes the whole stream as an array.
    ("streaming-3.1", "oasts-tanstack.yaml//<diagnostics>"),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "streaming-3.1",
        "oasts-tanstack.yaml//types/operations/drainticks.ts",
    ),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "streaming-3.1",
        "oasts-tanstack.yaml//types/operations/probeticks.ts",
    ),
    // the event-stream request body takes untyped text-data events as well as bytes.
    (
        "streaming-3.1",
        "oasts-tanstack.yaml//types/operations/publishticks.ts",
    ),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "streaming-3.1",
        "oasts-tanstack.yaml//types/operations/readreport.ts",
    ),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "streaming-3.1",
        "oasts-tanstack.yaml//types/operations/watchguardedticks.ts",
    ),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "streaming-3.1",
        "oasts-tanstack.yaml//types/operations/watchranged.ts",
    ),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "streaming-3.1",
        "oasts-tanstack.yaml//types/operations/watchticks.ts",
    ),
    // the event-stream request body frames iterable text-data events with `iterableBody` and `encodeSseTextEvents`.
    (
        "streaming-3.1",
        "oasts-transform-validated.yaml//client/operations/publisheither.ts",
    ),
    // the event-stream request body frames iterable text-data events with `iterableBody` and `encodeSseTextEvents`.
    (
        "streaming-3.1",
        "oasts-transform-validated.yaml//client/operations/publishticks.ts",
    ),
    // each SSE branch decodes untyped text-data events (`data: "text"`) with no per-event codec.
    (
        "streaming-3.1",
        "oasts-transform-validated.yaml//client/operations/readreport.ts",
    ),
    // each SSE branch decodes untyped text-data events (`data: "text"`) with no per-event codec.
    (
        "streaming-3.1",
        "oasts-transform-validated.yaml//client/operations/watchguardedticks.ts",
    ),
    // each SSE branch decodes untyped text-data events (`data: "text"`) with no per-event codec.
    (
        "streaming-3.1",
        "oasts-transform-validated.yaml//client/operations/watchranged.ts",
    ),
    // each SSE branch decodes untyped text-data events (`data: "text"`) with no per-event codec.
    (
        "streaming-3.1",
        "oasts-transform-validated.yaml//client/operations/watchticks.ts",
    ),
    // the untyped events have no per-event codec.
    (
        "streaming-3.1",
        "oasts-transform-validated.yaml//client/transform/operations/readreport.ts",
    ),
    // the untyped events have no per-event codec.
    (
        "streaming-3.1",
        "oasts-transform-validated.yaml//client/transform/operations/watchguardedticks.ts",
    ),
    // the untyped events have no per-event codec.
    (
        "streaming-3.1",
        "oasts-transform-validated.yaml//client/transform/operations/watchranged.ts",
    ),
    // the untyped events have no per-event codec.
    (
        "streaming-3.1",
        "oasts-transform-validated.yaml//client/transform/operations/watchticks.ts",
    ),
    // OASTS2118 warns on every object SSE `schema`, which in 3.2 describes the whole stream as an array.
    (
        "streaming-3.1",
        "oasts-transform-validated.yaml//<diagnostics>",
    ),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "streaming-3.1",
        "oasts-transform-validated.yaml//types/operations/drainticks.ts",
    ),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "streaming-3.1",
        "oasts-transform-validated.yaml//types/operations/probeticks.ts",
    ),
    // the event-stream request body takes untyped text-data events as well as bytes.
    (
        "streaming-3.1",
        "oasts-transform-validated.yaml//types/operations/publishticks.ts",
    ),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "streaming-3.1",
        "oasts-transform-validated.yaml//types/operations/readreport.ts",
    ),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "streaming-3.1",
        "oasts-transform-validated.yaml//types/operations/watchguardedticks.ts",
    ),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "streaming-3.1",
        "oasts-transform-validated.yaml//types/operations/watchranged.ts",
    ),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "streaming-3.1",
        "oasts-transform-validated.yaml//types/operations/watchticks.ts",
    ),
    // the per-event check is built from the untyped event and no longer names the object schema.
    (
        "streaming-3.1",
        "oasts-transform-validated.yaml//validators/operations/drainticks.ts",
    ),
    // the per-event check is built from the untyped event and no longer names the object schema.
    (
        "streaming-3.1",
        "oasts-transform-validated.yaml//validators/operations/probeticks.ts",
    ),
    // the per-event check is built from the untyped event and no longer names the object schema.
    (
        "streaming-3.1",
        "oasts-transform-validated.yaml//validators/operations/readreport.ts",
    ),
    // the per-event check is built from the untyped event and no longer names the object schema.
    (
        "streaming-3.1",
        "oasts-transform-validated.yaml//validators/operations/watchguardedticks.ts",
    ),
    // the per-event check is built from the untyped event and no longer names the object schema.
    (
        "streaming-3.1",
        "oasts-transform-validated.yaml//validators/operations/watchranged.ts",
    ),
    // the per-event check is built from the untyped event and no longer names the object schema.
    (
        "streaming-3.1",
        "oasts-transform-validated.yaml//validators/operations/watchticks.ts",
    ),
    // the event-stream request body frames iterable text-data events with `iterableBody` and `encodeSseTextEvents`.
    (
        "streaming-3.1",
        "oasts-transform.yaml//client/operations/publisheither.ts",
    ),
    // the event-stream request body frames iterable text-data events with `iterableBody` and `encodeSseTextEvents`.
    (
        "streaming-3.1",
        "oasts-transform.yaml//client/operations/publishticks.ts",
    ),
    // each SSE branch decodes untyped text-data events (`data: "text"`) with no per-event codec.
    (
        "streaming-3.1",
        "oasts-transform.yaml//client/operations/readreport.ts",
    ),
    // each SSE branch decodes untyped text-data events (`data: "text"`) with no per-event codec.
    (
        "streaming-3.1",
        "oasts-transform.yaml//client/operations/watchguardedticks.ts",
    ),
    // each SSE branch decodes untyped text-data events (`data: "text"`) with no per-event codec.
    (
        "streaming-3.1",
        "oasts-transform.yaml//client/operations/watchranged.ts",
    ),
    // each SSE branch decodes untyped text-data events (`data: "text"`) with no per-event codec.
    (
        "streaming-3.1",
        "oasts-transform.yaml//client/operations/watchticks.ts",
    ),
    // the untyped events have no per-event codec.
    (
        "streaming-3.1",
        "oasts-transform.yaml//client/transform/operations/readreport.ts",
    ),
    // the untyped events have no per-event codec.
    (
        "streaming-3.1",
        "oasts-transform.yaml//client/transform/operations/watchguardedticks.ts",
    ),
    // the untyped events have no per-event codec.
    (
        "streaming-3.1",
        "oasts-transform.yaml//client/transform/operations/watchranged.ts",
    ),
    // the untyped events have no per-event codec.
    (
        "streaming-3.1",
        "oasts-transform.yaml//client/transform/operations/watchticks.ts",
    ),
    // OASTS2118 warns on every object SSE `schema`, which in 3.2 describes the whole stream as an array.
    ("streaming-3.1", "oasts-transform.yaml//<diagnostics>"),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "streaming-3.1",
        "oasts-transform.yaml//types/operations/drainticks.ts",
    ),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "streaming-3.1",
        "oasts-transform.yaml//types/operations/probeticks.ts",
    ),
    // the event-stream request body takes untyped text-data events as well as bytes.
    (
        "streaming-3.1",
        "oasts-transform.yaml//types/operations/publishticks.ts",
    ),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "streaming-3.1",
        "oasts-transform.yaml//types/operations/readreport.ts",
    ),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "streaming-3.1",
        "oasts-transform.yaml//types/operations/watchguardedticks.ts",
    ),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "streaming-3.1",
        "oasts-transform.yaml//types/operations/watchranged.ts",
    ),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "streaming-3.1",
        "oasts-transform.yaml//types/operations/watchticks.ts",
    ),
    // the event-stream request body frames iterable text-data events with `iterableBody` and `encodeSseTextEvents`.
    (
        "streaming-3.1",
        "oasts.yaml//client/operations/publisheither.ts",
    ),
    // the event-stream request body frames iterable text-data events with `iterableBody` and `encodeSseTextEvents`.
    (
        "streaming-3.1",
        "oasts.yaml//client/operations/publishticks.ts",
    ),
    // each SSE branch decodes untyped text-data events (`data: "text"`) with no per-event codec.
    (
        "streaming-3.1",
        "oasts.yaml//client/operations/readreport.ts",
    ),
    // each SSE branch decodes untyped text-data events (`data: "text"`) with no per-event codec.
    (
        "streaming-3.1",
        "oasts.yaml//client/operations/watchguardedticks.ts",
    ),
    // each SSE branch decodes untyped text-data events (`data: "text"`) with no per-event codec.
    (
        "streaming-3.1",
        "oasts.yaml//client/operations/watchranged.ts",
    ),
    // each SSE branch decodes untyped text-data events (`data: "text"`) with no per-event codec.
    (
        "streaming-3.1",
        "oasts.yaml//client/operations/watchticks.ts",
    ),
    // OASTS2118 warns on every object SSE `schema`, which in 3.2 describes the whole stream as an array.
    ("streaming-3.1", "oasts.yaml//<diagnostics>"),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "streaming-3.1",
        "oasts.yaml//types/operations/drainticks.ts",
    ),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "streaming-3.1",
        "oasts.yaml//types/operations/probeticks.ts",
    ),
    // the event-stream request body takes untyped text-data events as well as bytes.
    (
        "streaming-3.1",
        "oasts.yaml//types/operations/publishticks.ts",
    ),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "streaming-3.1",
        "oasts.yaml//types/operations/readreport.ts",
    ),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "streaming-3.1",
        "oasts.yaml//types/operations/watchguardedticks.ts",
    ),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "streaming-3.1",
        "oasts.yaml//types/operations/watchranged.ts",
    ),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "streaming-3.1",
        "oasts.yaml//types/operations/watchticks.ts",
    ),
    // the per-event check is built from the untyped event and no longer names the object schema.
    (
        "streaming-3.1",
        "oasts.yaml//validators/operations/drainticks.ts",
    ),
    // the per-event check is built from the untyped event and no longer names the object schema.
    (
        "streaming-3.1",
        "oasts.yaml//validators/operations/probeticks.ts",
    ),
    // the per-event check is built from the untyped event and no longer names the object schema.
    (
        "streaming-3.1",
        "oasts.yaml//validators/operations/readreport.ts",
    ),
    // the per-event check is built from the untyped event and no longer names the object schema.
    (
        "streaming-3.1",
        "oasts.yaml//validators/operations/watchguardedticks.ts",
    ),
    // the per-event check is built from the untyped event and no longer names the object schema.
    (
        "streaming-3.1",
        "oasts.yaml//validators/operations/watchranged.ts",
    ),
    // the per-event check is built from the untyped event and no longer names the object schema.
    (
        "streaming-3.1",
        "oasts.yaml//validators/operations/watchticks.ts",
    ),
    // the event-stream request body frames iterable text-data events with `iterableBody` and `encodeSseTextEvents`.
    (
        "strict-flags-3.1",
        "oasts-client.yaml//client/operations/publishticks.ts",
    ),
    // each SSE branch decodes untyped text-data events (`data: "text"`) with no per-event codec.
    (
        "strict-flags-3.1",
        "oasts-client.yaml//client/operations/watchticks.ts",
    ),
    // OASTS2118 warns on every object SSE `schema`, which in 3.2 describes the whole stream as an array.
    ("strict-flags-3.1", "oasts-client.yaml//<diagnostics>"),
    // `Tick` is pruned because only the SSE `schema` referenced it and that schema no longer types the events.
    (
        "strict-flags-3.1",
        "oasts-client.yaml//types/components/tick.ts",
    ),
    // the event-stream request body takes untyped text-data events as well as bytes.
    (
        "strict-flags-3.1",
        "oasts-client.yaml//types/operations/publishticks.ts",
    ),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "strict-flags-3.1",
        "oasts-client.yaml//types/operations/watchticks.ts",
    ),
    // `Tick` is pruned because only the SSE `schema` referenced it and that schema no longer types the events.
    (
        "strict-flags-3.1",
        "oasts-client.yaml//validators/components/tick.ts",
    ),
    // the per-event check is built from the untyped event and no longer names the object schema.
    (
        "strict-flags-3.1",
        "oasts-client.yaml//validators/operations/watchticks.ts",
    ),
    // OASTS2118 warns on every object SSE `schema`, which in 3.2 describes the whole stream as an array.
    ("strict-flags-3.1", "oasts-msw.yaml//<diagnostics>"),
    // each SSE response body is untyped text-data events the kernel frames (`sse-text`) or pre-framed bytes.
    (
        "strict-flags-3.1",
        "oasts-msw.yaml//msw/handlers/watchticks.ts",
    ),
    // each SSE response body is untyped text-data events the kernel frames (`sse-text`) or pre-framed bytes.
    ("strict-flags-3.1", "oasts-msw.yaml//msw/paths.ts"),
    // `Tick` is pruned because only the SSE `schema` referenced it and that schema no longer types the events.
    (
        "strict-flags-3.1",
        "oasts-msw.yaml//types/components/tick.ts",
    ),
    // the event-stream request body takes untyped text-data events as well as bytes.
    (
        "strict-flags-3.1",
        "oasts-msw.yaml//types/operations/publishticks.ts",
    ),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "strict-flags-3.1",
        "oasts-msw.yaml//types/operations/watchticks.ts",
    ),
    // the event-stream request body frames iterable text-data events with `iterableBody` and `encodeSseTextEvents`.
    (
        "strict-flags-3.1",
        "oasts-tanstack.yaml//client/operations/publishticks.ts",
    ),
    // each SSE branch decodes untyped text-data events (`data: "text"`) with no per-event codec.
    (
        "strict-flags-3.1",
        "oasts-tanstack.yaml//client/operations/watchticks.ts",
    ),
    // OASTS2118 warns on every object SSE `schema`, which in 3.2 describes the whole stream as an array.
    ("strict-flags-3.1", "oasts-tanstack.yaml//<diagnostics>"),
    // `Tick` is pruned because only the SSE `schema` referenced it and that schema no longer types the events.
    (
        "strict-flags-3.1",
        "oasts-tanstack.yaml//types/components/tick.ts",
    ),
    // the event-stream request body takes untyped text-data events as well as bytes.
    (
        "strict-flags-3.1",
        "oasts-tanstack.yaml//types/operations/publishticks.ts",
    ),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "strict-flags-3.1",
        "oasts-tanstack.yaml//types/operations/watchticks.ts",
    ),
    // the event-stream request body frames iterable text-data events with `iterableBody` and `encodeSseTextEvents`.
    (
        "strict-flags-3.1",
        "oasts-transform.yaml//client/operations/publishticks.ts",
    ),
    // each SSE branch decodes untyped text-data events (`data: "text"`) with no per-event codec.
    (
        "strict-flags-3.1",
        "oasts-transform.yaml//client/operations/watchticks.ts",
    ),
    // `Tick` is pruned because only the SSE `schema` referenced it and that schema no longer types the events.
    (
        "strict-flags-3.1",
        "oasts-transform.yaml//client/transform/components/tick.ts",
    ),
    // the untyped events have no per-event codec.
    (
        "strict-flags-3.1",
        "oasts-transform.yaml//client/transform/operations/watchticks.ts",
    ),
    // OASTS2118 warns on every object SSE `schema`, which in 3.2 describes the whole stream as an array.
    ("strict-flags-3.1", "oasts-transform.yaml//<diagnostics>"),
    // `Tick` is pruned because only the SSE `schema` referenced it and that schema no longer types the events.
    (
        "strict-flags-3.1",
        "oasts-transform.yaml//types/components/tick.ts",
    ),
    // the event-stream request body takes untyped text-data events as well as bytes.
    (
        "strict-flags-3.1",
        "oasts-transform.yaml//types/operations/publishticks.ts",
    ),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "strict-flags-3.1",
        "oasts-transform.yaml//types/operations/watchticks.ts",
    ),
    // OASTS2118 warns on every object SSE `schema`, which in 3.2 describes the whole stream as an array.
    ("strict-flags-3.1", "oasts.yaml//<diagnostics>"),
    // `Tick` is pruned because only the SSE `schema` referenced it and that schema no longer types the events.
    ("strict-flags-3.1", "oasts.yaml//types/components/tick.ts"),
    // the event-stream request body takes untyped text-data events as well as bytes.
    (
        "strict-flags-3.1",
        "oasts.yaml//types/operations/publishticks.ts",
    ),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "strict-flags-3.1",
        "oasts.yaml//types/operations/watchticks.ts",
    ),
    // OASTS2118 warns on every object SSE `schema`, which in 3.2 describes the whole stream as an array.
    ("strict-flags-3.1", "oasts-zod-mini.yaml//<diagnostics>"),
    // `Tick` is pruned because only the SSE `schema` referenced it and that schema no longer types the events.
    (
        "strict-flags-3.1",
        "oasts-zod-mini.yaml//types/components/tick.ts",
    ),
    // the event-stream request body takes untyped text-data events as well as bytes.
    (
        "strict-flags-3.1",
        "oasts-zod-mini.yaml//types/operations/publishticks.ts",
    ),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "strict-flags-3.1",
        "oasts-zod-mini.yaml//types/operations/watchticks.ts",
    ),
    // `Tick` is pruned because only the SSE `schema` referenced it and that schema no longer types the events.
    (
        "strict-flags-3.1",
        "oasts-zod-mini.yaml//zod/components/tick.ts",
    ),
    // the per-event check is built from the untyped event and no longer names the object schema.
    (
        "strict-flags-3.1",
        "oasts-zod-mini.yaml//zod/operations/watchticks.ts",
    ),
    // OASTS2118 warns on every object SSE `schema`, which in 3.2 describes the whole stream as an array.
    ("strict-flags-3.1", "oasts-zod.yaml//<diagnostics>"),
    // `Tick` is pruned because only the SSE `schema` referenced it and that schema no longer types the events.
    (
        "strict-flags-3.1",
        "oasts-zod.yaml//types/components/tick.ts",
    ),
    // the event-stream request body takes untyped text-data events as well as bytes.
    (
        "strict-flags-3.1",
        "oasts-zod.yaml//types/operations/publishticks.ts",
    ),
    // each SSE branch renders `SseEvent<string>`, its object `schema` no longer typing the events.
    (
        "strict-flags-3.1",
        "oasts-zod.yaml//types/operations/watchticks.ts",
    ),
    // `Tick` is pruned because only the SSE `schema` referenced it and that schema no longer types the events.
    ("strict-flags-3.1", "oasts-zod.yaml//zod/components/tick.ts"),
    // the per-event check is built from the untyped event and no longer names the object schema.
    (
        "strict-flags-3.1",
        "oasts-zod.yaml//zod/operations/watchticks.ts",
    ),
];

/// `-3.1` fixtures whose document declares another line, so there is no 3.1 run to compare with.
const NOT_DECLARED_3_1: &[&str] = &["validators-conjunction-ref-3.1"];

const DIAGNOSTICS: &str = "<diagnostics>";

#[test]
fn every_3_1_fixture_compiles_identically_when_declared_3_2() {
    let fixtures = workspace_root().join("fixtures");
    let mut names = fs::read_dir(&fixtures)
        .expect("fixtures directory should be readable")
        .map(|entry| {
            entry
                .expect("fixture entry should be readable")
                .file_name()
                .into_string()
                .expect("fixture names are UTF-8")
        })
        .filter(|name| name.ends_with("-3.1") && !NOT_DECLARED_3_1.contains(&name.as_str()))
        .collect::<Vec<_>>();
    names.sort();

    let mut unexpected = Vec::new();
    let mut observed = BTreeSet::new();
    let mut compared = 0_usize;
    let mut emitting = 0_usize;
    for name in &names {
        let source = fixtures.join(name);
        // A fetched corpus keeps its document out of the checkout; there is nothing to compile.
        if !source.join("openapi.yaml").is_file() {
            continue;
        }
        let baseline_root = TempDir::new().expect("temp directory");
        let candidate_root = TempDir::new().expect("temp directory");
        let baseline_dir = baseline_root.path().join(name);
        let candidate_dir = candidate_root.path().join(name);
        copy_tree(&source, &baseline_dir);
        copy_tree(&source, &candidate_dir);
        assert!(
            redeclare_as_3_2(&candidate_dir) > 0,
            "{name}: no document root declares openapi 3.1.x"
        );

        let baseline = compile_fixture(&baseline_dir, baseline_root.path());
        let candidate = compile_fixture(&candidate_dir, candidate_root.path());
        compared += 1;
        if baseline.keys().any(|key| !key.ends_with(DIAGNOSTICS)) {
            emitting += 1;
        }
        for key in baseline
            .keys()
            .chain(candidate.keys())
            .collect::<BTreeSet<_>>()
        {
            if baseline.get(key) == candidate.get(key) {
                continue;
            }
            observed.insert((name.clone(), key.clone()));
            if !EXPECTED_DIFFERENCES.contains(&(name.as_str(), key.as_str())) {
                unexpected.push(format!(
                    "{name}: {key}\n--- 3.1\n{}\n--- 3.2\n{}",
                    baseline.get(key).map_or("<absent>", String::as_str),
                    candidate.get(key).map_or("<absent>", String::as_str),
                ));
            }
        }
    }

    let stale = EXPECTED_DIFFERENCES
        .iter()
        .filter(|(fixture, key)| !observed.contains(&((*fixture).to_owned(), (*key).to_owned())))
        .collect::<Vec<_>>();
    assert!(
        unexpected.is_empty(),
        "declaring 3.2 changed output no 3.2 rule accounts for:\n{}",
        unexpected.join("\n\n")
    );
    assert!(
        stale.is_empty(),
        "expected differences that no longer occur: {stale:?}"
    );
    // A run that compared nothing would pass vacuously.
    assert!(compared >= 40, "compared only {compared} fixtures");
    assert!(emitting >= 30, "only {emitting} fixtures emitted files");
}

/// Compiles every config file at the root of `directory`, keyed as [`EXPECTED_DIFFERENCES`] describes. Each spec's source digest is replaced by a placeholder, since it hashes the rewritten bytes, and the temporary root by another, since the two runs live under different ones.
fn compile_fixture(directory: &Path, root: &Path) -> BTreeMap<String, String> {
    let root_text = root.to_str().expect("temp paths are UTF-8");
    let mut configs = fs::read_dir(directory)
        .expect("fixture copy should be readable")
        .map(|entry| entry.expect("fixture entry should be readable").path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("oasts") && name.ends_with(".yaml"))
        })
        .collect::<Vec<_>>();
    configs.sort();
    assert!(
        !configs.is_empty(),
        "{}: no config file",
        directory.display()
    );

    let mut outputs = BTreeMap::new();
    for config_path in configs {
        let config_name = config_path
            .file_name()
            .and_then(|name| name.to_str())
            .expect("config names are UTF-8")
            .to_owned();
        let workspace = match load_config(Some(&config_path), directory) {
            Ok(workspace) => workspace,
            Err(diagnostics) => {
                outputs.insert(
                    format!("{config_name}//{DIAGNOSTICS}"),
                    render(&diagnostics, root_text),
                );
                continue;
            }
        };
        for spec in workspace.specs {
            let prefix = format!("{config_name}/{}", spec.name.unwrap_or_default());
            let mut graph_sink = DiagnosticSink::new();
            let digest = load_graph(&spec.config, &mut InputRecorder::off(), &mut graph_sink)
                .map(|graph| source_digest(&graph.source_tuples()));
            let mut sink = DiagnosticSink::new();
            sink.extend(workspace.diagnostics.iter().cloned());
            let files = compile(
                &spec.config,
                FetcherHandle::None,
                true,
                &mut InputRecorder::off(),
                &mut sink,
            );
            for file in files.into_iter().flatten() {
                let content = match &digest {
                    Some(digest) => file.content.replace(digest.as_str(), "<source digest>"),
                    None => file.content,
                };
                outputs.insert(format!("{prefix}/{}", file.relative_path), content);
            }
            outputs.insert(
                format!("{prefix}/{DIAGNOSTICS}"),
                render(sink.as_slice(), root_text),
            );
        }
    }
    outputs
}

fn render(diagnostics: &[Diagnostic], root: &str) -> String {
    diagnostics
        .iter()
        .map(|diagnostic| format!("{diagnostic:?}").replace(root, "<root>"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Rewrites every YAML document under `directory` whose root declares `openapi: 3.1.x` to declare `3.2.0`, returning how many it rewrote. Every document, not just the entry, so a referenced one does not differ from the entry and draw a warning of its own.
fn redeclare_as_3_2(directory: &Path) -> usize {
    let mut paths = Vec::new();
    yaml_paths(directory, &mut paths);
    let mut rewritten = 0;
    for path in paths {
        let text = fs::read_to_string(&path).expect("fixture YAML is UTF-8");
        let mut relabelled = String::with_capacity(text.len());
        for line in text.split_inclusive('\n') {
            let declared = line
                .strip_prefix("openapi:")
                .map(|value| value.trim().trim_matches(['\'', '"']));
            if declared.is_some_and(|value| value.starts_with("3.1.")) {
                relabelled.push_str("openapi: 3.2.0");
                if line.ends_with('\n') {
                    relabelled.push('\n');
                }
            } else {
                relabelled.push_str(line);
            }
        }
        if relabelled != text {
            fs::write(&path, relabelled).expect("fixture copy should be writable");
            rewritten += 1;
        }
    }
    rewritten
}

fn yaml_paths(directory: &Path, paths: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(directory).expect("fixture copy should be readable") {
        let path = entry.expect("fixture entry should be readable").path();
        if path.is_dir() {
            yaml_paths(&path, paths);
        } else if path
            .extension()
            .is_some_and(|extension| extension == "yaml" || extension == "yml")
        {
            paths.push(path);
        }
    }
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("fixture copy directory");
    for entry in fs::read_dir(from).expect("fixture should be readable") {
        let path = entry.expect("fixture entry should be readable").path();
        let name = path.file_name().expect("entries have names");
        // Output a local generate left behind is scratch, never input.
        if name
            .to_str()
            .is_some_and(|name| name.starts_with("generated"))
        {
            continue;
        }
        if path.is_dir() {
            copy_tree(&path, &to.join(name));
        } else {
            fs::copy(&path, to.join(name)).expect("fixture file copy");
        }
    }
}

fn compiled_client_module(operation: &str) -> String {
    let directory = workspace_root().join("fixtures/rules-3.2");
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
