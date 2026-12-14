import {
  AuthAccessWriteScope,
  type AuthEnvironmentScope,
  AuthEnvironmentMaintainScope,
  AuthFilesystemReadScope,
  AuthFilesystemWriteScope,
  AuthPreviewOperateScope,
  AuthProvidersManageScope,
  AuthSettingsWriteScope,
  AuthStandardClientScopes,
  AuthTerminalOperateScope,
  AuthTerminalReadScope,
} from "@noli/contracts";
import type { AuthSessionId, MeshClientKind } from "@noli/contracts";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";
import * as Semaphore from "effect/Semaphore";
import * as Stream from "effect/Stream";

import * as SessionStore from "../auth/SessionStore.ts";
import * as MeshControl from "./MeshControl.ts";
import * as MeshIngress from "./MeshIngress.ts";

// Who may reach this server is decided by Mesh grants on this machine, never by a remote session.
const FULL_CONTROL_SCOPES = AuthStandardClientScopes.filter(
  (scope) => scope !== AuthAccessWriteScope,
);

/**
 * Chat only: threads, their turns and pull requests. No terminals, no file browsing or editing,
 * no loopback previews or tunnels (the helper refuses it SSH too), and nothing that changes or
 * updates this machine.
 */
const CHAT_ONLY_EXCLUDED: ReadonlySet<AuthEnvironmentScope> = new Set([
  AuthTerminalReadScope,
  AuthTerminalOperateScope,
  AuthFilesystemReadScope,
  AuthFilesystemWriteScope,
  AuthPreviewOperateScope,
  AuthEnvironmentMaintainScope,
  AuthSettingsWriteScope,
  AuthProvidersManageScope,
]);
const CHAT_ONLY_SCOPES = FULL_CONTROL_SCOPES.filter((scope) => !CHAT_ONLY_EXCLUDED.has(scope));

/** The scopes a controller's session carries for its grant's role. An unknown role gets chat only. */
export const meshControllerScopes = (role: string): ReadonlyArray<AuthEnvironmentScope> =>
  role === "control" || role === "control_fleet_sync" ? FULL_CONTROL_SCOPES : CHAT_ONLY_SCOPES;

export class MeshSessionError extends Schema.TaggedError<MeshSessionError>()("MeshSessionError", {
  reason: Schema.Literals(["not_granted", "helper_unavailable", "issue_failed"]),
  cause: Schema.optionalKey(Schema.Defect()),
}) {
  override get message(): string {
    return this.reason === "not_granted"
      ? "This device holds no Mesh grant on this server."
      : "Could not open a session for the paired device.";
  }
}

export class MeshSessions extends Context.Service<
  MeshSessions,
  {
    /**
     * The session this server keeps for a paired controller, issued on first use. The Mesh
     * pairing is the only pairing: the controller never presents a code of its own. `kind`, what
     * the controller says it is, only labels the session; the grant's role alone sets its scopes.
     */
    readonly tokenFor: (
      peer: MeshIngress.MeshPeer,
      kind?: MeshClientKind,
    ) => Effect.Effect<string, MeshSessionError>;
    /** Ends a controller's session and closes its live connections now. Its grant is the caller's business. */
    readonly end: (controllerId: string) => Effect.Effect<void>;
  }
>()("noli/mesh/MeshSessions") {}

const make = Effect.gen(function* () {
  const sessions = yield* SessionStore.SessionStore;
  const control = yield* MeshControl.MeshControl;
  const ingress = yield* MeshIngress.MeshIngress;
  // Keyed by controller, and valid only for the grant generation and role it was issued under: a
  // device that pairs again, even with the same key, never gets the earlier grant's token, and one
  // whose access changed never keeps the earlier scopes.
  const held = new Map<
    string,
    {
      readonly generation: string;
      readonly role: string;
      readonly sessionId: AuthSessionId;
      readonly token: string;
    }
  >();
  const lock = yield* Semaphore.make(1);

  const endUnlocked = (controllerId: string) =>
    Effect.suspend(() => {
      const session = held.get(controllerId);
      // Forgotten first, so the removal this causes is not mistaken for a revocation by the user.
      held.delete(controllerId);
      return ingress.closeController(controllerId).pipe(
        Effect.andThen(
          session === undefined
            ? Effect.void
            : sessions.revoke(session.sessionId).pipe(
                Effect.catch((cause) =>
                  Effect.logWarning("Could not end a Mesh controller session", { cause }),
                ),
                Effect.asVoid,
              ),
        ),
      );
    });
  // Under the lock that issues tokens, so a session issued meanwhile is never left behind or cut.
  const end: MeshSessions["Service"]["end"] = (controllerId) =>
    lock.withPermits(1)(endUnlocked(controllerId));

  const tokenFor: MeshSessions["Service"]["tokenFor"] = Effect.fn("MeshSessions.tokenFor")(
    function* (peer, kind) {
      const { controllerId } = peer;
      // The helper only hands in granted controllers; the name for the session list comes from
      // the same grant, and a grant that vanished meanwhile gets no session.
      const status = yield* control.status.pipe(
        Effect.mapError((cause) => new MeshSessionError({ reason: "helper_unavailable", cause })),
      );
      const grant = status.controllers.find((entry) => entry.controller_id === controllerId);
      if (grant === undefined) return yield* new MeshSessionError({ reason: "not_granted" });
      const current = held.get(controllerId);
      if (
        current !== undefined &&
        current.generation === grant.generation &&
        current.role === grant.role &&
        (yield* sessions.verify(current.token).pipe(Effect.isSuccess))
      ) {
        return current.token;
      }
      held.delete(controllerId);
      const issued = yield* sessions
        .issue({
          subject: MeshIngress.meshSessionSubject(peer),
          method: "bearer-access-token",
          scopes: meshControllerScopes(grant.role),
          client: {
            label: `${grant.name.trim() || "Paired device"} (Mesh)`,
            deviceType: kind === "mobile" ? "mobile" : "desktop",
          },
          // One row per controller, also across restarts of this server.
          replaceActiveForSubjectAndMethod: true,
        })
        .pipe(Effect.mapError((cause) => new MeshSessionError({ reason: "issue_failed", cause })));
      held.set(controllerId, {
        generation: grant.generation,
        role: grant.role,
        sessionId: issued.sessionId,
        token: issued.token,
      });
      return issued.token;
    },
    (effect) => lock.withPermits(1)(effect),
  );

  // Revoking in Mesh ends the session: the helper closes that controller's connections, and the
  // grant is then missing from its status, or back under a new generation after pairing again. A
  // changed role keeps the session (admission bounds it by the role each connection names) and
  // gets a new token on the next request for one.
  yield* ingress.disconnects.pipe(
    Stream.debounce("250 millis"),
    Stream.runForEach(() =>
      Effect.suspend(() => {
        // The helper is asked outside the lock. Only a session still the one seen before asking
        // is ended, so a session issued meanwhile is never cut.
        const seen = [...held].map(([controllerId, session]) => ({ controllerId, ...session }));
        if (seen.length === 0) return Effect.void;
        return control.status.pipe(
          Effect.flatMap((status) => {
            const granted = new Set(
              status.controllers.map((entry) => `${entry.controller_id}:${entry.generation}`),
            );
            const gone = seen.filter(
              (session) => !granted.has(`${session.controllerId}:${session.generation}`),
            );
            return lock.withPermits(1)(
              Effect.forEach(
                gone,
                (session) =>
                  held.get(session.controllerId)?.sessionId === session.sessionId
                    ? endUnlocked(session.controllerId)
                    : Effect.void,
                { discard: true },
              ),
            );
          }),
          Effect.ignore,
        );
      }),
    ),
    Effect.forkScoped,
  );

  // Revoking the session in this app's own session list ends the Mesh grant too. Otherwise the
  // controller would simply be issued a new session on its next connection.
  yield* sessions.streamChanges.pipe(
    Stream.runForEach((change) => {
      if (change.type !== "clientRemoved") return Effect.void;
      const entry = [...held].find(([, session]) => session.sessionId === change.sessionId);
      if (entry === undefined) return Effect.void;
      const [controllerId, session] = entry;
      held.delete(controllerId);
      // A session that merely expired is issued again on the next connection.
      return sessions.verify(session.token).pipe(
        Effect.catchTags({ SessionTokenExpiredError: () => Effect.void }),
        Effect.matchEffect({
          onSuccess: () => Effect.void,
          onFailure: () =>
            control
              .request({ op: "revoke", controller_id: controllerId })
              .pipe(Effect.andThen(ingress.closeController(controllerId))),
        }),
        Effect.ignore,
      );
    }),
    Effect.forkScoped,
  );

  return MeshSessions.of({ tokenFor, end });
});

export const layer = Layer.effect(MeshSessions, make);
