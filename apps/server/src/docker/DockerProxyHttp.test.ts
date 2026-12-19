import { describe, expect, it } from "@effect/vitest";

import { requestFraming, type Header } from "./DockerProxyHttp.ts";

const head = (headers: ReadonlyArray<Header>) => ({
  method: "POST",
  target: "/containers/create",
  version: "HTTP/1.1",
  headers,
});

describe("DockerProxyHttp.requestFraming", () => {
  it.each([
    [[], { kind: "none" }],
    [[["Content-Length", "0"]], { kind: "none" }],
    [[["content-length", "12"]], { kind: "length", length: 12 }],
    [[["Transfer-Encoding", "Chunked"]], { kind: "chunked" }],
  ] as const)("reads %j", (headers, expected) => {
    expect(requestFraming(head(headers))).toEqual(expected);
  });

  // Each could be read one way here and another by the daemon on the same connection.
  it.each([
    [
      [
        ["Content-Length", "5"],
        ["Transfer-Encoding", "chunked"],
      ],
    ],
    [
      [
        ["Content-Length", "5"],
        ["Content-Length", "5"],
      ],
    ],
    [[["Content-Length", "5, 7"]]],
    [[["Content-Length", "0x10"]]],
    [[["Content-Length", "-1"]]],
    [[["Transfer-Encoding", "gzip, chunked"]]],
    [
      [
        ["Transfer-Encoding", "chunked"],
        ["Transfer-Encoding", "chunked"],
      ],
    ],
    [[["Transfer-Encoding", "identity"]]],
  ] as const)("refuses %j", (headers) => {
    expect(requestFraming(head(headers))).toBeNull();
  });
});
