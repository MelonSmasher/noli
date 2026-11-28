declare global {
  interface Window { __noliUnsupportedWebView?: string[] }
}

/** static/webkit-check.js has replaced the page with update instructions when
 * the system WebKit lacks features the UI relies on, and told the native shell
 * so quitting doesn't wait for draft storage. SvelteKit awaits `init` before
 * loading any route, so the app never starts underneath that message. */
export async function init() {
  // Never settles. Not `Promise.withResolvers`: it is one of the features an
  // unsupported engine may lack, and calling it would reject instead.
  if (window.__noliUnsupportedWebView) await new Promise<never>(() => {});
}
