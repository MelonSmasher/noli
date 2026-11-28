/// <reference types="bun" />
import { expect, test } from "bun:test";
import { noliCommand, slashCommands } from "./slash-commands";

test("only complete Noli command tokens are reserved", () => {
  expect(noliCommand("  /settle \n")).toEqual({ name: "settle", command: "threads.settle", hasArguments: false });
  expect(noliCommand("/unsettle")).toEqual({ name: "unsettle", command: "threads.unsettle", hasArguments: false });
  expect(noliCommand("/archive")).toEqual({ name: "archive", command: "threads.archive", hasArguments: false });
  for (const text of ["/settlement", "/archive-extra", "/compact", "Please /settle", "/toString"]) {
    expect(noliCommand(text)).toBeNull();
  }
});

test("arguments including multiline content cannot become a lifecycle action", () => {
  expect(noliCommand("/settle now")?.hasArguments).toBe(true);
  expect(noliCommand("/archive\nkeep this message")?.hasArguments).toBe(true);
  expect(noliCommand("/unsettle\tplease")?.hasArguments).toBe(true);
});

test("local commands are discoverable without a catalog and own conflicting names", () => {
  expect(slashCommands(null).map((command) => command.name)).toEqual(["settle", "unsettle", "archive"]);
  const commands = slashCommands([
    { name: "settle", source: "extension" },
    { name: "compact", source: "OMP" },
  ]);
  expect(commands.filter((command) => command.name === "settle").map((command) => command.source)).toEqual(["Noli"]);
  expect(commands.find((command) => command.name === "compact")?.source).toBe("OMP");
});

test("host-owned entries rank with the built-ins and reserve their names; none are implied", () => {
  const native = [{ name: "code", source: "OMP" }, { name: "compact", source: "OMP" }];
  const open = { name: "code", description: "Open this workspace in VS Code", source: "Noli" };
  expect(slashCommands(native, [open]).map(command => `${command.name}:${command.source}`)).toEqual(["settle:Noli", "unsettle:Noli", "archive:Noli", "code:Noli", "compact:OMP"]);
  // Mobile has no editors: without local entries the agent keeps the name.
  expect(slashCommands(native).map(command => `${command.name}:${command.source}`)).toEqual(["settle:Noli", "unsettle:Noli", "archive:Noli", "code:OMP", "compact:OMP"]);
});
