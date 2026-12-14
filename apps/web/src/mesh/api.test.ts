import { afterEach, describe, expect, it, vi } from "@effect/vitest";
import * as Effect from "effect/Effect";

import * as MeshApi from "./api";

describe("Mesh API", { concurrent: false }, () => {
  afterEach(() => {
    Reflect.deleteProperty(globalThis, "window");
    vi.unstubAllGlobals();
  });

  it.effect("long-polls status with `after` as a query, not inside the path", () => {
    const fetchMock = vi.fn().mockResolvedValue(new Response(null, { status: 503 }));
    vi.stubGlobal("fetch", fetchMock);
    Object.defineProperty(globalThis, "window", {
      configurable: true,
      value: {
        location: { href: "http://127.0.0.1:3773/", origin: "http://127.0.0.1:3773" },
      },
    });

    return Effect.gen(function* () {
      yield* Effect.exit(MeshApi.waitStatus(41));

      const url = new URL(new Request(fetchMock.mock.calls[0]?.[0]).url);
      expect(url.pathname).toBe("/api/mesh/status/wait");
      expect(url.search).toBe("?after=41");
    });
  });
});
