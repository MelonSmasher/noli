import { describe, expect, it } from "vite-plus/test";

import { resolveSessionCookieName } from "./utils.ts";

describe("session cookie isolation", () => {
  it("isolates loopback web servers by port and server state", () => {
    const first = resolveSessionCookieName({
      mode: "web",
      port: 5775,
      instanceKey: "/tmp/t3-agent-one",
    });
    const second = resolveSessionCookieName({
      mode: "web",
      port: 5775,
      instanceKey: "/tmp/t3-agent-two",
    });

    expect(first).toMatch(/^t3_session_5775_[a-f0-9]{12}$/);
    expect(second).toMatch(/^t3_session_5775_[a-f0-9]{12}$/);
    expect(first).not.toBe(second);
  });

});
