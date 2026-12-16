import { EnvironmentId, meshPeerLinkUrl, ThreadId, TurnItemId } from "@noli/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  ANOTHER_ADDRESS,
  linkRequestAnswerInput,
  linkRequestFailureMessage,
  linkRequestInitialMachine,
  linkRequestTarget,
  linkRequestTargetName,
} from "./linkRequest.ts";

const item = {
  id: TurnItemId.make("turn-item:link-request:1"),
  threadId: ThreadId.make("thread-1"),
};

describe("linkRequestAnswerInput", () => {
  const vps = {
    environmentId: EnvironmentId.make("environment-vps"),
    label: "VPS",
    urls: ["https://vps.ts.net", "http://10.0.0.2:3773"],
  };

  it("answers with the machine picked and every address known for it", () => {
    expect(
      linkRequestAnswerInput(item, {
        type: "link",
        target: vps,
        access: "auto",
        pairingCode: "  abc  ",
      }),
    ).toEqual({
      threadId: item.threadId,
      turnItemId: item.id,
      answer: { type: "link", ...vps, access: "auto", pairingCode: "abc" },
    });
    expect(
      linkRequestAnswerInput(item, {
        type: "link",
        target: { url: " https://box.ts.net " },
        access: "auto",
        pairingCode: "abc",
      }),
    ).toMatchObject({ answer: { urls: ["https://box.ts.net"] } });
  });

  it("links a paired server over the Mesh with no code, and never an address without one", () => {
    const paired = { ...vps, urls: [meshPeerLinkUrl("c".repeat(64))] };
    expect(linkRequestAnswerInput(item, { type: "link", target: paired, access: "auto" })).toEqual({
      threadId: item.threadId,
      turnItemId: item.id,
      answer: { type: "link", ...paired, access: "auto" },
    });
    expect(linkRequestAnswerInput(item, { type: "link", target: vps, access: "auto" })).toBeNull();
    expect(
      linkRequestAnswerInput(item, {
        type: "link",
        target: { url: "https://box.ts.net" },
        access: "auto",
      }),
    ).toBeNull();
  });
});

describe("linkRequestInitialMachine", () => {
  const machine = (label: string, id: string) => ({
    environmentId: EnvironmentId.make(id),
    label,
    machine: "server" as const,
    connected: true,
    connectOnly: false,
    linked: false,
    urls: [meshPeerLinkUrl("c".repeat(64))],
  });
  const machines = [machine("Laptop", "environment-laptop"), machine("box", "environment-box")];

  it("opens on the machine the agent named, its hint, or the host of an address it gave", () => {
    expect(linkRequestInitialMachine({ environmentId: machines[0]!.environmentId }, machines)).toBe(
      machines[0]!.environmentId,
    );
    expect(linkRequestInitialMachine({ hint: "my box" }, machines)).toBe(
      machines[1]!.environmentId,
    );
    expect(linkRequestInitialMachine({ url: "https://box/" }, machines)).toBe(
      machines[1]!.environmentId,
    );
    // An id beside an address is unauthenticated, so only the address counts.
    expect(
      linkRequestInitialMachine(
        { url: "https://elsewhere", environmentId: machines[0]!.environmentId },
        machines,
      ),
    ).toBeNull();
  });
});

describe("linkRequestTarget", () => {
  const box = {
    environmentId: EnvironmentId.make("environment-box"),
    label: "Box",
    machine: "server",
    connected: true,
    connectOnly: false,
    linked: false,
    urls: ["http://10.0.0.2:3773", "https://box.noliconnect.example/"],
  } as const;

  it("takes a machine from an address the agent gave only where this app already reaches it", () => {
    // Anything can answer at an address as the box, so an id beside one is not trusted.
    const unfamiliar = {
      url: "https://other.example",
      environmentId: box.environmentId,
      label: "Box",
    };
    expect(linkRequestTarget(unfamiliar, [box], null)).toEqual({ kind: "address" });
    expect(linkRequestTarget(unfamiliar, [box], box.environmentId)).toEqual({ kind: "address" });
    expect(linkRequestTargetName(unfamiliar)).toBe("https://other.example");
    // A username in the address must not pass for the host the code goes to.
    expect(linkRequestTargetName({ url: "https://box.noliconnect.example@other.example/x" })).toBe(
      "https://other.example",
    );
    // A known address in another spelling is the box, linked at its own addresses only.
    expect(
      linkRequestTarget({ url: "https://BOX.noliconnect.example:443/mcp" }, [box], null),
    ).toEqual({
      kind: "machine",
      environmentId: box.environmentId,
      label: "Box",
      urls: box.urls,
      linked: false,
    });
    expect(linkRequestTarget({ url: "http://box.noliconnect.example" }, [box], null)).toEqual({
      kind: "address",
    });
    expect(linkRequestTarget({ url: "not a url" }, [box], null)).toEqual({ kind: "address" });
    expect(
      linkRequestTarget({ url: "blob:https://box.noliconnect.example/1" }, [box], null),
    ).toEqual({ kind: "address" });
    // A private address two machines share names neither.
    const mini = { ...box, environmentId: EnvironmentId.make("environment-mini") };
    expect(linkRequestTarget({ url: "http://10.0.0.2:3773" }, [box, mini], null)).toEqual({
      kind: "address",
    });
  });

  it("links the machine the agent named or the user picked, at the addresses this app has", () => {
    expect(linkRequestTarget({ environmentId: box.environmentId }, [box], null)).toMatchObject({
      kind: "machine",
      label: "Box",
      urls: box.urls,
    });
    expect(linkRequestTarget({}, [box], box.environmentId)).toMatchObject({ kind: "machine" });
    expect(linkRequestTarget({}, [box], ANOTHER_ADDRESS)).toEqual({ kind: "address" });
    expect(linkRequestTarget({}, [box], null)).toEqual({ kind: "none" });
  });
});

describe("linkRequestFailureMessage", () => {
  it("passes through only known user-facing errors", () => {
    expect(
      linkRequestFailureMessage({ _tag: "PeerLinkRequestError", message: "Already answered." }),
    ).toBe("Already answered.");
    expect(linkRequestFailureMessage({ _tag: "SchemaError", message: "code=abc" })).toBe(
      "Could not answer the request. Try again.",
    );
  });
});
