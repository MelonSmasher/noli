import { type MeshCommand, MeshError, MeshRoute, MeshStatus } from "@t3tools/contracts";
import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";
import { HttpClient, HttpClientRequest } from "effect/http";
import { msg } from "gt-react";

import * as PrimaryEnvironmentHttpLayer from "../environments/primary/httpLayer";
import { resolvePrimaryEnvironmentHttpUrl } from "../environments/primary/target";
import { m } from "../i18n/messages";

// Pairing and dialling wait on the other machine; the helper bounds both well below this.
const REQUEST_TIMEOUT = "30 seconds";

const MeshFailure = Schema.Struct({ reason: MeshError.fields.reason, detail: Schema.String });

const serverUnavailable = () =>
  new MeshError({
    reason: "unavailable",
    detail: m(msg("This machine's server did not answer.")),
  });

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

export const status = Effect.suspend(() =>
  call(MeshStatus, HttpClientRequest.get(resolvePrimaryEnvironmentHttpUrl("/api/mesh/status"))),
);

export const run = (command: MeshCommand) =>
  Effect.suspend(() => call(MeshStatus, post("/api/mesh/command", command)));

export const openRoute = (instanceId: string) =>
  Effect.suspend(() => call(MeshRoute, post("/api/mesh/route", { instanceId })));
