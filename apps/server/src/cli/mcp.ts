import * as Console from "effect/Console";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as References from "effect/References";
import * as Schema from "effect/Schema";
import * as CliError from "effect/cli/CliError";
import * as Command from "effect/cli/Command";
import * as Flag from "effect/cli/Flag";
import * as GlobalFlag from "effect/cli/GlobalFlag";
import * as HttpClient from "effect/http/HttpClient";
import * as HttpClientResponse from "effect/http/HttpClientResponse";

import { readLiveServerRuntimeState } from "../serverRuntimeState.ts";
import { authLocationFlags, resolveCliAuthConfig } from "./config.ts";

const ANSWER_TIMEOUT = Duration.seconds(5);

const encodeUrl = Schema.encodeEffect(Schema.fromJsonString(Schema.Struct({ url: Schema.String })));

const mcpUrlCommand = Command.make("url", {
  ...authLocationFlags,
  json: Flag.Boolean("json").pipe(
    Flag.withDescription("Emit JSON instead of the bare URL."),
    Flag.withDefault(false),
  ),
}).pipe(
  Command.withDescription("Print the MCP URL of the Noli server running on this machine."),
  Command.withHandler(
    Effect.fn("cli.mcp.url")(function* (flags) {
      // Printing an address must not create a Noli home.
      const config = yield* resolveCliAuthConfig(flags, yield* GlobalFlag.LogLevel, {
        quietLogs: true,
        prepareDirectories: false,
      });
      const running = yield* readLiveServerRuntimeState(config.serverRuntimeStatePath).pipe(
        Effect.provideService(References.MinimumLogLevel, "None"),
      );
      if (Option.isNone(running)) {
        return yield* new CliError.UserError({
          cause: "server-not-running",
          userMessage: `No running Noli server uses ${config.baseDir}. Start Noli, then retry.`,
        });
      }
      const { origin } = new URL(running.value.origin);
      // The recorded process can be alive and not serve; this needs no sign-in.
      yield* (yield* HttpClient.HttpClient).get(`${origin}/.well-known/noli/environment`).pipe(
        Effect.flatMap(HttpClientResponse.filterStatusOk),
        Effect.timeout(ANSWER_TIMEOUT),
        Effect.scoped,
        Effect.mapError(
          (cause) =>
            new CliError.UserError({
              cause,
              userMessage: `The Noli server at ${origin} did not answer. Check that it is running, then retry.`,
            }),
        ),
      );
      const url = `${origin}/mcp`;
      // Apart from the URL, so that a script can read standard output.
      yield* Console.error("Only agents on this machine can reach this URL.");
      yield* Console.log(flags.json ? yield* encodeUrl({ url }) : url);
    }),
  ),
);

export const mcpCommand = Command.make("mcp").pipe(
  Command.withDescription("Connect agents outside Noli to this environment over MCP."),
  Command.withSubcommands([mcpUrlCommand]),
);
