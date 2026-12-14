import type { ProviderDriverKind } from "@noli/contracts";
import { T } from "gt-react";

/** What turning on usage access lets Noli read for this agent. Keep in step with its usage reader. */
export function UsageAccessReads({ driver }: { readonly driver: ProviderDriverKind }) {
  switch (driver) {
    // Claude's limits and resets are read with Noli's own sign-in, which needs no access.
    case "opencode":
      return <T>Reads the token counts in its usage database, in the home Noli manages for it.</T>;
    case "antigravity":
      return <T>Reads its conversation history, and its sign-in to ask Google for your limits.</T>;
    case "cursor":
      return <T>Asks Grok Build for your account's usage, using the API key you gave Noli.</T>;
    default:
      return <T>Reads its session history.</T>;
  }
}
