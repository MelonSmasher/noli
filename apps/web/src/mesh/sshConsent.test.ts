import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import { describe, expect, it } from "vite-plus/test";

import { withSshConsent } from "./sshConsent";

/** A server that refuses until the user agreed once, and a user who answers `answer`. */
const fakeServer = (answer: boolean) => {
  const calls: Array<string> = [];
  let agreed = false;
  return {
    calls,
    open: Effect.suspend(() => {
      calls.push("open");
      return agreed ? Effect.succeed("opened") : Effect.fail("consent" as const);
    }),
    consent: {
      needsConsent: (error: unknown) => error === "consent",
      ask: async () => {
        calls.push("ask");
        return answer;
      },
      addLines: Effect.sync(() => {
        calls.push("add lines");
        agreed = true;
      }),
    },
  };
};

describe("withSshConsent", () => {
  it("asks before Noli first changes ~/.ssh/config, adds its lines, then opens", async () => {
    const server = fakeServer(true);
    expect(await withSshConsent(server.open, server.consent)).toEqual(Exit.succeed("opened"));
    expect(server.calls).toEqual(["open", "ask", "add lines", "open"]);

    // The server keeps the lines: the next open asks nothing.
    server.calls.length = 0;
    await withSshConsent(server.open, server.consent);
    expect(server.calls).toEqual(["open"]);
  });

  it("changes nothing and opens nothing when the user declines", async () => {
    const server = fakeServer(false);
    expect(await withSshConsent(server.open, server.consent)).toBe("declined");
    expect(server.calls).toEqual(["open", "ask"]);
  });

  it("passes any other failure through without asking", async () => {
    const server = fakeServer(true);
    const refused = Effect.suspend(() => {
      server.calls.push("open");
      return Effect.fail("chat only" as const);
    });
    expect(await withSshConsent(refused, server.consent)).toEqual(Exit.fail("chat only"));
    expect(server.calls).toEqual(["open"]);
  });
});
