import { AuthAccessReadScope, AuthAccessWriteScope, EnvironmentHttpApi } from "@noli/contracts";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as Stream from "effect/Stream";
import * as HttpApiBuilder from "effect/http-api/HttpApiBuilder";

import {
  annotateEnvironmentRequest,
  failEnvironmentInternal,
  requireEnvironmentScope,
} from "../auth/http.ts";
import * as FleetSync from "./FleetSync.ts";

/** The scopes match the WebSocket RPCs `subscribeFleet` and `fleet.setGrant`. */
export const layer = HttpApiBuilder.group(
  EnvironmentHttpApi,
  "fleet",
  Effect.fnUntraced(function* (handlers) {
    const fleetSync = yield* FleetSync.FleetSync;

    return handlers
      .handle(
        "view",
        Effect.fn("environment.fleet.view")(function* (args) {
          yield* annotateEnvironmentRequest(args.endpoint.identifier);
          yield* requireEnvironmentScope(AuthAccessReadScope);
          // The view stream starts with the current view.
          const view = yield* Stream.runHead(fleetSync.view);
          if (Option.isNone(view)) return yield* failEnvironmentInternal("internal_error");
          return view.value;
        }),
      )
      .handle(
        "setGrant",
        Effect.fn("environment.fleet.setGrant")(function* (args) {
          yield* annotateEnvironmentRequest(args.endpoint.identifier);
          yield* requireEnvironmentScope(AuthAccessWriteScope);
          yield* fleetSync.setGrant(args.payload);
        }),
      );
  }),
);
