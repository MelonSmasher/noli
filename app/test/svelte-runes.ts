// Bun test preload: compiles `.svelte.ts` modules (runes) the way Vite does,
// so stores can be exercised directly. Components are not compiled.
import { plugin } from "bun";
import { compileModule } from "svelte/compiler";

const transpiler = new Bun.Transpiler({ loader: "ts", trimUnusedImports: false });

plugin({
  name: "svelte-runes",
  setup(build) {
    build.onLoad({ filter: /\.svelte\.ts$/ }, async ({ path }) => {
      // Strip types first: Svelte's module compiler takes JavaScript.
      const js = transpiler.transformSync(await Bun.file(path).text());
      const compiled = compileModule(js, { filename: path, generate: "client", dev: false }).js.code;
      // Bun resolves bare Svelte to the server runtime, whose untrack is a no-op.
      const client = new URL("../node_modules/svelte/src/index-client.js", import.meta.url).href;
      return { contents: compiled.replaceAll('from "svelte"', `from ${JSON.stringify(client)}`), loader: "js" };
    });
  },
});
