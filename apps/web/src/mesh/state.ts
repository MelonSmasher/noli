import * as Effect from "effect/Effect";
import * as Stream from "effect/Stream";
import { Atom } from "effect/reactivity";

import * as MeshApi from "./api";

// An incoming pairing request appears without anything on this device asking for it.
const STATUS_POLL_INTERVAL = "2 seconds";

/**
 * Polls only while something shows it. Null while this machine's server is unreachable, so a
 * dropped poll does not end the stream.
 */
export const meshStatusAtom = Atom.make(
  Stream.tick(STATUS_POLL_INTERVAL).pipe(
    Stream.mapEffect(() => MeshApi.status.pipe(Effect.orElseSucceed(() => null))),
  ),
).pipe(Atom.withLabel("mesh:status"));

/**
 * This machine's OpenSSH aliases for its paired machines, read again whenever the paired
 * machines change (keyed by their ids), and after writing them.
 */
export const meshSshStatusAtom = Atom.family((_pairedInstanceIds: string) =>
  Atom.make(MeshApi.sshStatus).pipe(Atom.withLabel("mesh:ssh")),
);
