/**
 * Renames the product as the bundles are built. Renaming it in source would touch thousands of
 * upstream strings and conflict with nearly every upstream change. Identifiers (`t3`,
 * `T3CODE_*`, `~/.t3`) stay: other programs and saved state depend on them.
 */
export const PRODUCT_NAME = "Noli";

const UPSTREAM_PRODUCT_NAME = "T3 Code";

// These name upstream's own folders on disk. Renaming them would point a migration at folders
// that belong to a different product.
const KEEPS_UPSTREAM_NAME =
  /[\\/]apps[\\/]desktop[\\/]src[\\/]app[\\/](?:DesktopUserData|DesktopLegacyLocalStorage)\.ts$/;

export const renameProduct = (text: string): string =>
  text.replaceAll(UPSTREAM_PRODUCT_NAME, PRODUCT_NAME);

/** A Vite and Rolldown plugin: first-party modules, translations and the HTML shell. */
export const productNamePlugin = () => ({
  name: "noli:product-name",
  enforce: "pre" as const,
  transform(code: string, id: string) {
    const path = id.split("?", 1)[0] ?? id;
    if (
      path.includes("/node_modules/") ||
      KEEPS_UPSTREAM_NAME.test(path) ||
      !code.includes(UPSTREAM_PRODUCT_NAME)
    ) {
      return null;
    }
    return { code: renameProduct(code), map: null };
  },
  transformIndexHtml(html: string) {
    return renameProduct(html);
  },
});
