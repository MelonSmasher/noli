// Mock `codex app-server` for Codex refresh tests. It ignores its arguments and follows
// $NOLI_CODEX_REFRESH_SCENARIO: "rotate" renews $CODEX_HOME/auth.json on `account/read` with
// `refreshToken: true`, as Codex does; "keep" answers with the account and renews nothing;
// "signedOut" answers with no account.
import * as NodeFS from "node:fs";
import * as NodeReadline from "node:readline";

const scenario = process.env.NOLI_CODEX_REFRESH_SCENARIO ?? "rotate";
const authPath = `${process.env.CODEX_HOME}/auth.json`;
const write = (message) => process.stdout.write(`${JSON.stringify(message)}\n`);

NodeReadline.createInterface({ input: process.stdin }).on("line", (line) => {
  const { id, method, params } = JSON.parse(line);
  if (method === undefined || id === undefined) return;
  switch (method) {
    case "initialize":
      return write({
        id,
        result: {
          userAgent: "mock-codex/0.177.3",
          codexHome: process.env.CODEX_HOME,
          platformFamily: "unix",
          platformOs: "linux",
        },
      });
    case "account/read": {
      const auth = JSON.parse(NodeFS.readFileSync(authPath, "utf8"));
      if (params?.refreshToken === true && scenario === "rotate") {
        if (!auth.tokens.refresh_token) process.exit(3);
        auth.tokens = {
          ...auth.tokens,
          access_token: process.env.NOLI_CODEX_RENEWED_ACCESS_TOKEN,
          refresh_token: "refresh-token-2",
        };
        NodeFS.writeFileSync(authPath, JSON.stringify(auth), { mode: 0o600 });
      }
      return write({
        id,
        result: {
          account:
            scenario === "signedOut"
              ? null
              : { type: "chatgpt", email: "a@example.com", planType: "pro" },
          requiresOpenaiAuth: true,
        },
      });
    }
    default:
      return write({ id, error: { code: -32601, message: `Method not found: ${method}` } });
  }
});
