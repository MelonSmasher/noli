import { markedTextEnglish, withI18nMessage } from "@noli/client-runtime/errors";
import {
  type MeshCommand,
  MeshError,
  type MeshOpenInEditorInput,
  type MeshOpenTerminalInput,
  MeshRoute,
  MeshSshStatus,
  MeshStatus,
  MeshStatusUpdate,
} from "@noli/contracts";
import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";
import { HttpClient, HttpClientRequest } from "effect/http";
import { msg } from "gt-react";

import * as PrimaryEnvironmentHttpLayer from "../environments/primary/httpLayer";
import { resolvePrimaryEnvironmentHttpUrl } from "../environments/primary/target";

// Pairing and dialling wait on the other machine; the helper bounds both well below this.
const REQUEST_TIMEOUT = "30 seconds";

const MeshFailure = Schema.Struct({ reason: MeshError.fields.reason, detail: Schema.String });

const SERVER_UNAVAILABLE = msg("This machine's server did not answer.");

const serverUnavailable = () =>
  withI18nMessage(
    new MeshError({ reason: "unavailable", detail: markedTextEnglish([SERVER_UNAVAILABLE]) }),
    SERVER_UNAVAILABLE,
  );

/** Mesh is managed on this machine's own server; a paired server never accepts these calls. */
const call = <S extends Schema.Top>(schema: S, request: HttpClientRequest.HttpClientRequest) =>
  HttpClient.execute(request).pipe(
    Effect.flatMap((response) => {
      if (response.status === 200) {
        return response.json.pipe(Effect.flatMap(Schema.decodeUnknownEffect(schema)));
      }
      if (response.status === 409) {
        return response.json.pipe(
          Effect.flatMap(Schema.decodeUnknownEffect(MeshFailure)),
          Effect.flatMap((failure) => Effect.fail(new MeshError(failure))),
        );
      }
      return Effect.fail(serverUnavailable());
    }),
    Effect.catchTags({
      HttpClientError: () => Effect.fail(serverUnavailable()),
      SchemaError: () => Effect.fail(serverUnavailable()),
    }),
    Effect.timeoutOrElse({
      duration: REQUEST_TIMEOUT,
      orElse: () => Effect.fail(serverUnavailable()),
    }),
    Effect.provide(PrimaryEnvironmentHttpLayer.layer),
  );

const post = (path: string, body: unknown) =>
  HttpClientRequest.post(resolvePrimaryEnvironmentHttpUrl(path)).pipe(
    HttpClientRequest.bodyJsonUnsafe(body),
  );

/**
 * A long poll: the status once its sequence moved past `afterSeq` (-1 answers at once), or the
 * same status after about 25 s.
 */
export const waitStatus = (afterSeq: number) =>
  Effect.suspend(() =>
    call(
      MeshStatusUpdate,
      HttpClientRequest.get(
        resolvePrimaryEnvironmentHttpUrl("/api/mesh/status/wait", { after: String(afterSeq) }),
      ),
    ),
  );

export const run = (command: MeshCommand) =>
  Effect.suspend(() => call(MeshStatus, post("/api/mesh/command", command)));

export const openRoute = (instanceId: string) =>
  Effect.suspend(() => call(MeshRoute, post("/api/mesh/route", { instanceId })));

/** Writes or refreshes the OpenSSH alias of every paired machine. */
export const refreshSsh = Effect.suspend(() => call(MeshSshStatus, post("/api/mesh/ssh", {})));

/** Opens a folder on a paired machine in an editor on this one, over its SSH alias. */
export const openInEditor = (input: MeshOpenInEditorInput) =>
  Effect.suspend(() => call(Schema.Struct({}), post("/api/mesh/editor", input)));

/** Opens a terminal on this machine with a login shell in a folder on a paired machine. */
export const openTerminal = (input: MeshOpenTerminalInput) =>
  Effect.suspend(() => call(Schema.Struct({}), post("/api/mesh/terminal", input)));
