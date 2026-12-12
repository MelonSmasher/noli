import { createMcpApprovalCodeCommand } from "@noli/client-runtime/state/peerPairingCode";
import { runAtomCommand, squashAtomCommandFailure } from "@noli/client-runtime/state/runtime";
import type {
  AuthMcpClientAccess,
  AuthPairingCredentialResult,
  EnvironmentId,
} from "@noli/contracts";
import * as Result from "effect/Result";

import { connectionAtomRuntime } from "../connection/runtime";
import { appAtomRegistry } from "../rpc/atomRegistry";

const mintMcpApprovalCode = createMcpApprovalCodeCommand(connectionAtomRuntime);

/** A fresh code on `environmentId` that approves one app's sign-in at `access`. */
export async function mintMcpApprovalCodeOn(
  environmentId: EnvironmentId,
  access: AuthMcpClientAccess,
): Promise<Result.Result<AuthPairingCredentialResult, unknown>> {
  const result = await runAtomCommand(
    appAtomRegistry,
    mintMcpApprovalCode,
    { environmentId, input: access },
    { reportFailure: false },
  );
  return result._tag === "Success"
    ? Result.succeed(result.value)
    : Result.fail(squashAtomCommandFailure(result));
}
