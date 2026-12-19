import { describe, expect, it } from "@effect/vitest";

import { codexDockerCommand } from "./codexDockerCommand.ts";

describe("codexDockerCommand", () => {
  it.each([
    ["/bin/bash -lc 'docker compose up -d'", "docker compose up -d"],
    [
      '/bin/bash -lc "docker run --rm -e \\"A=b c\\" alpine echo hi"',
      'docker run --rm -e "A=b c" alpine echo hi',
    ],
    ["docker ps -a", "docker ps -a"],
    ["bash -c 'docker buildx build -t app .'", "docker buildx build -t app ."],
    ["/bin/zsh -lc 'docker-compose -f ci.yml -p app up'", "docker-compose -f ci.yml -p app up"],
  ])("words %s for Docker", (command, script) => {
    expect(codexDockerCommand(command)).toBe(script);
  });

  it.each([
    ["an expansion", "/bin/bash -lc 'docker run $IMAGE'"],
    ["a backquote", "/bin/bash -lc 'docker run `cat image`'"],
    ["a redirection", "/bin/bash -lc 'docker logs api > out.txt'"],
    ["a pipe", "/bin/bash -lc 'docker ps | grep api'"],
    ["a list", "/bin/bash -lc 'docker ps; docker images'"],
    ["a background job", "/bin/bash -lc 'docker compose up &'"],
    ["two commands joined", "/bin/bash -lc 'cd app && docker compose up'"],
    ["a newline", "/bin/bash -lc 'docker ps\ndocker images'"],
    ["an assignment before it", "/bin/bash -lc 'DOCKER_HOST=tcp://box:2375 docker ps'"],
    ["another engine's host", "/bin/bash -lc 'docker -H tcp://box:2375 ps'"],
    ["a context", "/bin/bash -lc 'docker --context prod ps'"],
    ["a config directory", "/bin/bash -lc 'docker --config /tmp/cfg ps'"],
    ["an option hiding the next", "/bin/bash -lc 'docker -l info -H tcp://box ps'"],
    ["compose aimed elsewhere", "/bin/bash -lc 'docker-compose -H tcp://box up'"],
    ["a builder", "/bin/bash -lc 'docker buildx build --builder remote .'"],
    ["buildx create", "/bin/bash -lc 'docker buildx create --use'"],
    ["buildx use", "/bin/bash -lc 'docker buildx use remote'"],
    ["another program", "/bin/bash -lc 'npm test'"],
    ["a program named like it", "/bin/bash -lc '/tmp/docker ps'"],
    ["an unclosed quote", "/bin/bash -lc 'docker run \"alpine'"],
  ])("leaves %s to Codex's usual prompt", (_case, command) => {
    expect(codexDockerCommand(command)).toBeNull();
  });
});
