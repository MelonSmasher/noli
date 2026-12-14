import * as NodeServices from "@effect/platform-node/NodeServices";
import { it as effectIt } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";
import { HttpClient, type HttpClientRequest, HttpClientResponse, UrlParams } from "effect/http";
import { assert, describe, expect, it } from "vite-plus/test";

import * as ClaudeResetCredits from "./claudeResetCredits.ts";

const NOW = Date.parse("2026-09-22T12:00:00.000Z");
const grant = (overrides: Record<string, unknown>) => ({
  id: "grant_a",
  resets_left: 1,
  usable_now: true,
  ...overrides,
});

const respond = (status: number, body: unknown) =>
  HttpClient.make((request) =>
    Effect.succeed(HttpClientResponse.fromWeb(request, Response.json(body, { status }))),
  );

describe("claudeResetCreditsToContract", () => {
  it("offers each kind of reset by its own grant", () => {
    const credits = ClaudeResetCredits.claudeResetCreditsToContract(
      {
        eligible: true,
        next_grant_id: "weekly_a",
        grants: [
          grant({ id: "weekly_a", clears: ["seven_day"], ends_at: "2026-12-10T22:00:00Z" }),
          grant({
            id: "fable_a",
            clears: ["seven_day_overage_included"],
            gives_back_weekly: true,
            ends_at: "2027-03-09T07:59:00Z",
          }),
          grant({ id: "fable_b", gives_back_weekly: true, type: "weekly" }),
          grant({ id: "session_a", type: "session" }),
          grant({ id: "spent", clears: ["seven_day"], resets_left: 0 }),
        ],
      },
      NOW,
    );
    expect(
      credits?.options?.map(({ creditId, label, availableCount }) => [
        creditId,
        label,
        availableCount,
      ]),
    ).toEqual([
      ["session_a", "5-hour reset", 1],
      ["weekly_a", "Weekly reset", 1],
      ["fable_a", "Fable reset", 2],
    ]);
    expect(credits).toMatchObject({ availableCount: 4, nextCreditId: "weekly_a" });
  });
});

effectIt.layer(NodeServices.layer)("readClaudeOauthUsage", (it) => {
  const read = (respond: (request: HttpClientRequest.HttpClientRequest) => Response) =>
    ClaudeResetCredits.readClaudeOauthUsage("oauth-token", "2.1.0").pipe(
      Effect.provideService(
        HttpClient.HttpClient,
        HttpClient.make((request) =>
          Effect.succeed(HttpClientResponse.fromWeb(request, respond(request))),
        ),
      ),
    );

  it.effect("reads the account's limits and grants with the CLI's request", () =>
    Effect.gen(function* () {
      const result = yield* read((request) => {
        expect(request.method).toBe("GET");
        expect(request.url).toBe("https://api.anthropic.com/api/oauth/usage");
        expect(UrlParams.toString(request.urlParams)).toBe("cedar_ember=1&skip_spend=1");
        expect(request.headers.authorization).toBe("Bearer oauth-token");
        expect(request.headers["anthropic-beta"]).toBe("oauth-2025-04-20");
        expect(request.headers["user-agent"]).toBe("claude-cli/2.1.0 (external, cli)");
        return Response.json({
          five_hour: null,
          seven_day: { utilization: 57, resets_at: "2026-12-18T23:00:00Z" },
          cedar_ember: { eligible: true, next_grant_id: "grant_a", grants: [grant({})] },
        });
      });
      assert(result._tag === "Read");
      expect(result.body.seven_day?.utilization).toBe(57);
      expect(
        ClaudeResetCredits.claudeResetCreditsToContract(result.body.cedar_ember, NOW),
      ).toMatchObject({ availableCount: 1, nextCreditId: "grant_a" });
    }),
  );

  it.effect("names each refusal instead of serving a reading", () =>
    Effect.gen(function* () {
      const cases: ReadonlyArray<[Response, ClaudeResetCredits.ClaudeOauthUsageRead]> = [
        [
          new Response("{}", { status: 429, headers: { "retry-after": "120" } }),
          { _tag: "RateLimited", retryAfterMs: 120_000 },
        ],
        [
          Response.json(
            { error: { message: "OAuth token does not meet scope requirement user:profile" } },
            { status: 403 },
          ),
          { _tag: "InsufficientScope" },
        ],
        [Response.json({ error: {} }, { status: 403 }), { _tag: "Failed", status: 403 }],
        [Response.json({}, { status: 500 }), { _tag: "Failed", status: 500 }],
        // A fieldless body is an in-band error, never an account without windows.
        [Response.json({ cedar_ember: null }), { _tag: "Failed", status: 200 }],
      ];
      for (const [response, expected] of cases) {
        expect(yield* read(() => response)).toEqual(expected);
      }
    }),
  );
});

const ClaimBody = Schema.fromJsonString(
  Schema.Struct({ program: Schema.String, grant_id: Schema.String, request_id: Schema.String }),
);
const decodeClaimBody = Schema.decodeEffect(ClaimBody);

const consume = (client: HttpClient.HttpClient, ids = { grantId: "grant_a", requestId: "r-1" }) =>
  ClaudeResetCredits.consumeClaudeResetCredit({
    login: Effect.succeed({ accessToken: "oauth-token", organizationUuid: "org-1" }),
    version: "2.1.0",
    ...ids,
  }).pipe(Effect.provideService(HttpClient.HttpClient, client), Effect.result);

effectIt.layer(NodeServices.layer)("consumeClaudeResetCredit", (it) => {
  it.effect("claims the grant for the organization", () =>
    Effect.gen(function* () {
      const client = HttpClient.make((request) =>
        Effect.gen(function* () {
          expect(request.method).toBe("POST");
          expect(request.url).toBe(
            "https://api.anthropic.com/api/organizations/org-1/reset_rate_limits",
          );
          expect(request.headers.authorization).toBe("Bearer oauth-token");
          const body =
            request.body._tag === "Uint8Array" ? new TextDecoder().decode(request.body.body) : "";
          expect(yield* decodeClaimBody(body)).toEqual({
            program: "cedar_ember",
            grant_id: "grant_a",
            request_id: "r-1",
          });
          return HttpClientResponse.fromWeb(request, Response.json({ result: "reset" }));
        }).pipe(Effect.orDie),
      );
      expect(yield* consume(client)).toMatchObject({ _tag: "Success", success: "reset" });
    }),
  );

  it.effect("maps each answer to an outcome or a failure", () =>
    Effect.gen(function* () {
      for (const [result, outcome] of [
        ["not_limited", "nothingToReset"],
        ["already_used", "alreadyRedeemed"],
        ["ineligible", "noCredit"],
      ] as const) {
        expect(yield* consume(respond(200, { result }))).toMatchObject({ success: outcome });
      }
      for (const client of [
        respond(200, { result: "cooldown" }),
        respond(429, {}),
        respond(401, {}),
      ]) {
        const result = yield* consume(client);
        expect(result).toMatchObject({ _tag: "Failure" });
        if (result._tag === "Failure") {
          expect(ClaudeResetCredits.isSettledClaudeResetCreditFailure(result.failure)).toBe(true);
        }
      }
      for (const client of [respond(500, {}), respond(200, { result: "unavailable" })]) {
        const unanswered = yield* consume(client);
        expect(unanswered).toMatchObject({ _tag: "Failure" });
        if (unanswered._tag === "Failure") {
          expect(ClaudeResetCredits.isSettledClaudeResetCreditFailure(unanswered.failure)).toBe(
            false,
          );
        }
      }
    }),
  );
});
