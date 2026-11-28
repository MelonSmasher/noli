import type { RoleRouteDto, RoutingPolicyDto } from "@melonsmasher/noli-contracts";

// Native IDs stay stable; Settings and the dock use the same names and order.
export const MODEL_ROLES = [
  { name: "default", label: "Main", description: "New conversations and the default for roles without an override." },
  { name: "smol", label: "Fast", description: "Quick work; the inherited default for titles and commit messages." },
  { name: "slow", label: "Deep thinking", description: "Difficult work requiring deeper reasoning." },
  { name: "plan", label: "Planning", description: "Planning work before implementation." },
  { name: "judge", label: "Judge", description: "Chooses a new Auto thread’s model and classifies Auto thinking effort; also handles OMP judgment tasks." },
  { name: "vision", label: "Vision", description: "Work involving images." },
  { name: "task", label: "Subagents", description: "The default for delegated agents." },
  { name: "advisor", label: "Advisor", description: "Background review and guidance." },
  { name: "review", label: "Review", description: "Independent code review loops" },
  { name: "council-1", label: "Council 1", description: "Council member 1; route each council role to a different provider" },
  { name: "council-2", label: "Council 2", description: "Council member 2; route each council role to a different provider" },
  { name: "council-3", label: "Council 3", description: "Council member 3; route each council role to a different provider" },
  { name: "tiny", label: "Small tasks", description: "Small utility tasks." },
  { name: "memory", label: "Memory", description: "Memory processing and consolidation." },
  { name: "commit", label: "Commit messages", description: "Generates local commit messages; inherits Fast, then Main." },
  { name: "title", label: "Thread titles", description: "Generates conversation titles; inherits Fast, then Main." },
] as const;

export function roleInheritanceLabel(role: string): string {
  if (role.startsWith("council-")) return "Not set";
  if (role === "review") return "Use Deep thinking, then Main";
  return role === "title" || role === "commit" ? "Use Fast, then Main" : "Use Main";
}

export function inheritedRoleRoute(policy: RoutingPolicyDto, role: string): RoleRouteDto | undefined {
  const own = policy.roles[role];
  if (own || role.startsWith("council-")) return own;
  if (role === "review") return policy.roles.slow ?? policy.roles.default;
  if (role === "title" || role === "commit") return policy.roles.smol ?? policy.roles.default;
  return policy.roles.default;
}
