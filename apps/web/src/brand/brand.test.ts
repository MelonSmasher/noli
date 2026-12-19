// oxlint-disable effecttsgo/node-builtin-import -- reads the boot splash markup the dot mark is copied into.
import * as NodeFS from "node:fs";
import { describe, expect, it } from "vite-plus/test";

import { DOT_MARK } from "@noli/shared/brand/dotMark";

describe("dot mark", () => {
  it("is drawn identically by the boot splash, which cannot import it", () => {
    const html = NodeFS.readFileSync(new URL("../../index.html", import.meta.url), "utf8");
    for (const path of [DOT_MARK.far, DOT_MARK.near, DOT_MARK.body])
      expect(html).toContain(`d="${path}"`);
    expect(html).toContain(`viewBox="${DOT_MARK.viewBox}"`);
  });
});
