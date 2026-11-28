import { expect, test } from "bun:test";
import type { RoleRouteDto, RoutingPolicyDto } from "@melonsmasher/noli-contracts";
import { inheritedRoleRoute, MODEL_ROLES, roleInheritanceLabel } from "./model-roles";

const route = (primary: string): RoleRouteDto => ({ primary, effort: null, fallbacks: [] });
const policy = (roles: RoutingPolicyDto["roles"]): RoutingPolicyDto => ({ roles } as RoutingPolicyDto);

test("review editor follows its own route, Deep thinking, then Main", () => {
  const main = route("main"), slow = route("slow"), review = route("review");
  expect(inheritedRoleRoute(policy({ default: main }), "review")).toBe(main);
  expect(inheritedRoleRoute(policy({ default: main, slow }), "review")).toBe(slow);
  expect(inheritedRoleRoute(policy({ default: main, slow, review }), "review")).toBe(review);
  expect(roleInheritanceLabel("review")).toBe("Use Deep thinking, then Main");
});

test("council editor never presents another member or Main as inherited", () => {
  for (const name of ["council-1", "council-2", "council-3"]) {
    const own = route(name);
    expect(inheritedRoleRoute(policy({ default: route("main"), slow: route("deep"), review: route("review") }), name)).toBeUndefined();
    expect(inheritedRoleRoute(policy({ default: route("main"), [name]: own }), name)).toBe(own);
    expect(roleInheritanceLabel(name)).toBe("Not set");
    expect<string | undefined>(MODEL_ROLES.find(role => role.name === name)?.label).toBe(name.replace("council-", "Council "));
  }
});

test("existing editor inheritance and machine-effective routes remain generic", () => {
  const main = route("main"), fast = route("fast"), machine = route("machine");
  const fleet = policy({ default: main, smol: fast });
  for (const name of ["title", "commit"]) expect(inheritedRoleRoute(fleet, name)).toBe(fast);
  expect(inheritedRoleRoute(fleet, "advisor")).toBe(main);
  expect(inheritedRoleRoute(policy({ ...fleet.roles, review: machine }), "review")).toBe(machine);
  expect(inheritedRoleRoute(fleet, "review")).toBe(main);
});