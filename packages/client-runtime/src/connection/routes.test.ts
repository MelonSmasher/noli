import { EnvironmentId } from "@noli/contracts";
import { describe, expect, it } from "@effect/vitest";
import * as Option from "effect/Option";

import { BearerConnectionProfile, type ConnectionRoute } from "./catalog.ts";
import { BearerConnectionTarget } from "./model.ts";
import { isDirectUploadConnection, upsertRoute } from "./routes.ts";

const ENVIRONMENT_ID = EnvironmentId.make("environment-1");

function direct(id: string, httpBaseUrl: string): ConnectionRoute {
  return {
    target: new BearerConnectionTarget({
      environmentId: ENVIRONMENT_ID,
      label: "Desk",
      connectionId: id,
    }),
    profile: Option.some(
      new BearerConnectionProfile({
        connectionId: id,
        environmentId: ENVIRONMENT_ID,
        label: "Desk",
        httpBaseUrl,
        wsBaseUrl: httpBaseUrl.replace(/^http/, "ws"),
      }),
    ),
  };
}

const LOOPBACK = direct("loopback", "http://127.0.0.1:3773/");
const FORWARD = direct("forward", "http://127.0.0.1:4001/");

describe("connection routes", () => {
  it("puts a newly paired route ahead of saved routes of the same kind", () => {
    const pasted = direct("localhost", "http://localhost:3773/");
    expect(upsertRoute([LOOPBACK, FORWARD], pasted)).toEqual([pasted, LOOPBACK, FORWARD]);
  });

  it("takes large uploads only on loopback and Mesh routes it reaches itself", () => {
    const connection = (httpBaseUrl: string) => ({ target: LOOPBACK.target, httpBaseUrl });
    const isDirect = (httpBaseUrl: string) => isDirectUploadConnection(connection(httpBaseUrl));
    expect(isDirect("http://127.0.0.1:3773/")).toBe(true);
    expect(isDirect("https://desk.tail1234.ts.net/")).toBe(true);
    expect(isDirect("http://100.101.102.103:3773/")).toBe(true);
    expect(isDirect("http://192.168.1.10:3773/")).toBe(false);
    expect(isDirect("https://desk.example.com/")).toBe(false);
    // A short MagicDNS name also resolves on a LAN, so only the server's view of the peer counts.
    expect(isDirect("http://desk:3773/")).toBe(false);
    expect(isDirectUploadConnection(connection("http://desk:3773/"), true)).toBe(true);
    expect(isDirectUploadConnection(null)).toBe(false);
  });
});
