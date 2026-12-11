/**
 * The fork ships under its own product name. Upstream spells its name in thousands of strings
 * across hundreds of files, so renaming it in source would conflict with almost every upstream
 * change. The bundles are renamed as they are built instead: this one file is the whole rename.
 *
 * Only the product name changes. Identifiers (`t3`, `T3CODE_*`, `~/.t3`, package names) stay,
 * because other programs and saved state depend on them.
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
