import { deleteReportHandler } from "../generated-msw/msw/handlers/deletereport.js";
import { getReportHandler } from "../generated-msw/msw/handlers/getreport.js";

// Each header takes the value the client reads it back as: an int64 a bigint, a date-time its wire text under the date representation, a list its items, and JSON content its schema's application type.
getReportHandler(({ respond }) =>
  respond({
    match: 200,
    status: 200,
    contentType: "application/json",
    body: { id: "r-1" },
    headers: {
      "X-Rate-Limit": 1,
      "X-Next": "cursor",
      "X-Tags": ["a", "b"],
      "X-Total": 9_007_199_254_740_993n,
      "X-Generated-At": "2026-01-02T03:04:05Z",
      "X-Signature": "sig",
      "X-Meta": { revision: 1n, owner: "ops" },
    },
  }),
);

getReportHandler(({ respond }) =>
  // @ts-expect-error the 200 response requires its X-Rate-Limit header, so it requires `headers`
  respond({ match: 200, status: 200, contentType: "application/json", body: { id: "r-1" } }),
);

getReportHandler(({ respond }) =>
  respond({
    match: 200,
    status: 200,
    contentType: "application/json",
    body: { id: "r-1" },
    // @ts-expect-error a required header is required inside `headers` too
    headers: { "X-Next": "cursor" },
  }),
);

getReportHandler(({ respond }) =>
  respond({
    match: 200,
    status: 200,
    contentType: "application/json",
    body: { id: "r-1" },
    headers: {
      "X-Rate-Limit": 1,
      // @ts-expect-error a header value is never null, though its schema admits it
      "X-Next": null,
    },
  }),
);

getReportHandler(({ respond }) =>
  respond({
    match: 200,
    status: 200,
    contentType: "application/json",
    body: { id: "r-1" },
    headers: {
      "X-Rate-Limit": 1,
      // @ts-expect-error a date-time header is written as its wire text, so it takes no Date
      "X-Generated-At": new Date(0),
    },
  }),
);

getReportHandler(({ respond }) =>
  respond({
    match: 200,
    status: 200,
    contentType: "application/json",
    body: { id: "r-1" },
    headers: {
      "X-Rate-Limit": 1,
      // @ts-expect-error an int64 under the bigint representation takes a bigint, never a number
      "X-Total": 7,
    },
  }),
);

getReportHandler(({ respond }) =>
  respond({
    match: 200,
    status: 200,
    contentType: "application/json",
    body: { id: "r-1" },
    headers: {
      "X-Rate-Limit": 1,
      // @ts-expect-error a non-JSON content header is the string it is, never a number
      "X-Signature": 7,
    },
  }),
);

// A range response's headers are all optional, so its arm takes `headers` or leaves it out.
getReportHandler(({ respond }) =>
  respond({ match: "4XX", status: 404, contentType: "application/json", body: { title: "missing" } }),
);

// A no-content response carries headers but still no payload.
deleteReportHandler(({ respond }) =>
  respond({ match: 204, status: 204, headers: { "X-Request-Id": "req-7" } }),
);

deleteReportHandler(({ respond }) =>
  // @ts-expect-error a no-content response carrying headers still takes no body
  respond({ match: 204, status: 204, headers: { "X-Request-Id": "req-7" }, body: undefined }),
);

deleteReportHandler(({ respond }) =>
  // @ts-expect-error a no-content response carrying headers still takes no content type
  respond({ match: 204, status: 204, headers: { "X-Request-Id": "req-7" }, contentType: "text/plain" }),
);
