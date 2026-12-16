// oxlint-disable effecttsgo/node-builtin-import -- Vitest setup runs before any Effect runtime and must finish synchronously.
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

// Every git child skips the host's global and system config: a developer's or runner's hooksPath,
// signing helper or ignore file would otherwise reach fixtures. Git reads ~/.config/git/ignore even
// without a global file, so this one points it away; repository config still wins.
const globalConfig = NodePath.join(NodeOS.tmpdir(), "noli-test-gitconfig");
const globalContent = "[core]\n\texcludesFile = /dev/null\n";
if (
  !NodeFS.existsSync(globalConfig) ||
  NodeFS.readFileSync(globalConfig, "utf8") !== globalContent
) {
  const staged = `${globalConfig}.${process.pid}`;
  NodeFS.writeFileSync(staged, globalContent);
  NodeFS.renameSync(staged, globalConfig);
}
process.env.GIT_CONFIG_GLOBAL = globalConfig;
process.env.GIT_CONFIG_NOSYSTEM = "1";

// Override inherited autocrlf, signing and init-branch settings through env so every git child gets stable fixtures.
const entries: ReadonlyArray<readonly [key: string, value: string]> = [
  ["core.autocrlf", "false"],
  ["core.filemode", "false"],
  ["core.longpaths", "true"],
  ["commit.gpgsign", "false"],
  ["tag.gpgsign", "false"],
  ["init.defaultBranch", "main"],
];

const existing = Number(process.env.GIT_CONFIG_COUNT ?? "0");
process.env.GIT_CONFIG_COUNT = String(existing + entries.length);
entries.forEach(([key, value], index) => {
  process.env[`GIT_CONFIG_KEY_${existing + index}`] = key;
  process.env[`GIT_CONFIG_VALUE_${existing + index}`] = value;
});
