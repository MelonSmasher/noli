// Project badge: a two-letter label with a stable per-project colour.

/** Initials of the first two words, else the first two letters. */
export function badgeInitials(name: string): string {
  const [first = "?", second] = name.split(/[^\p{L}\p{N}]+/u).filter(Boolean);
  const raw = second ? first.charAt(0) + second.charAt(0) : first.slice(0, 2);
  return raw.toUpperCase();
}

/** Stable hue from the project identity, independent of its execution machine. */
export function badgeHue(id: string): number {
  let h = 0;
  for (const ch of id) h = (h * 31 + ch.charCodeAt(0)) % 360;
  return h;
}
