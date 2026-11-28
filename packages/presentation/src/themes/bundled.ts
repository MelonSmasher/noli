import { EVERGRUV_SOURCES } from "./evergruv/sources";
import { readVariants } from "./openvsx";
import type { Theme } from "./palette";

export const EVERGRUV_ID = "georglauterbach.evergruv";

/**
 * Evergruv by Georg Lauterbach (MIT), shipped with the package, read from its
 * verbatim extension files exactly like an Open VSX install.
 */
export function evergruvTheme(): Theme {
  const encoder = new TextEncoder();
  const files = Object.fromEntries(Object.entries(EVERGRUV_SOURCES).map(([path, text]) => [`extension/${path}`, encoder.encode(text)]));
  return { id: EVERGRUV_ID, name: "Evergruv", publisher: "georglauterbach", version: "0.6.0", variants: readVariants(JSON.parse(EVERGRUV_SOURCES["package.json"]!), files, "Evergruv") };
}
