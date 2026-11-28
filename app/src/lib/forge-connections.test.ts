import { expect, test } from "bun:test";
import { deploymentBase, deploymentOrigin, forgeAccessLinks, githubAppName } from "./forge-connections";

test("deployment addresses keep explicit path prefixes and reject non-deployment input", () => {
  expect(deploymentBase("git.example.com")).toBe("https://git.example.com");
  expect(deploymentBase("https://git.example.com/")).toBe("https://git.example.com");
  expect(deploymentBase("https://Example.com/gitlab/")).toBe("https://example.com/gitlab");
  expect(deploymentOrigin("gitlab", "https://example.com/gitlab").rest_base).toBe("https://example.com/gitlab/api/v4");
  expect(deploymentOrigin("github", "https://github.com").rest_base).toBe("https://api.github.com");
  for (const input of ["https://user:secret@git.example.com", "https://git.example.com/?private_token=x", "https://git.example.com/#x", "ssh://git.example.com", "intranet", ""]) {
    expect(deploymentBase(input)).toBeNull();
  }
});

test("editing a GitLab deployment preserves its human-configured Artifact Registry endpoint", () => {
  const previous = { ...deploymentOrigin("gitlab", "https://git.example.com"), artifact_registry_base: "https://ar.example.com/npm" };
  expect(deploymentOrigin("gitlab", previous.web_base, previous).artifact_registry_base).toBe(previous.artifact_registry_base);
  expect(deploymentOrigin("github", "https://github.com", previous).artifact_registry_base).toBeNull();
});

test("GitHub App explanations become install and configure actions on this deployment only", () => {
  const notInstalled = forgeAccessLinks("Noli Tasks isn't installed on any GitHub account, so GitHub hides private repositories from Noli. Install it, then reconnect this account. https://github.com/apps/noli-tasks/installations/new", "https://github.com");
  expect(notInstalled).toEqual({ text: "Noli Tasks isn't installed on any GitHub account, so GitHub hides private repositories from Noli. Install it, then reconnect this account.", links: [{ label: "Install Noli Tasks on GitHub", url: "https://github.com/apps/noli-tasks/installations/new" }] });
  const notGranted = forgeAccessLinks("Noli Tasks is installed, but none of its installations grants access to acme/repo. Add the repository to an installation's repository access, or install the app on the account that owns it. https://github.com/settings/installations/41 https://github.com/organizations/acme/settings/installations/42 https://github.com/apps/noli-tasks/installations/new", "https://github.com");
  expect(notGranted.text).toBe("Noli Tasks is installed, but none of its installations grants access to acme/repo. Add the repository to an installation's repository access, or install the app on the account that owns it.");
  expect(notGranted.links.map(link => link.label)).toEqual(["Configure repository access", "Configure repository access for acme", "Install Noli Tasks on GitHub"]);
  // Other origins, other routes and genuine 404 text stay plain.
  for (const [message, base] of [
    ["Forge returned HTTP 404.\nNot Found\nhttps://docs.github.com/rest/repos/repos", "https://github.com"],
    ["Install it. https://evil.example/apps/noli-tasks/installations/new", "https://github.com"],
    ["Install it. https://github.com/apps/noli-tasks/installations/new?next=x", "https://github.com"],
    ["Configure it. https://github.com/settings/installations/41", null],
  ] as const) expect(forgeAccessLinks(message, base)).toEqual({ text: message, links: [] });
  expect(githubAppName("https://ghe.example.com/apps/acme-tasks/installations/new")).toBe("Acme Tasks");
});
