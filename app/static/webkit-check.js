// Runs before the app bundle. The macOS app draws its UI in WKWebView, which
// uses the system WebKit, and Safari updates are what replace it. The UI relies
// on WebKit from Safari 17.4 or later: color-mix() throughout the styles, the
// CSS Custom Highlight API (conversation find), @scope, Promise.withResolvers,
// Element.checkVisibility and the Popover API (menus, the terminal's selection
// menu). macOS 12 Monterey can install Safari 17.6, but a Mac still on Safari 15
// or 16 would render a broken window. WebKit also withholds popovers from an app
// linked against an SDK older than macOS 14, even on Safari 17.6 (see
// src-tauri/build.rs). In either case this replaces the page with what to
// install, and src/hooks.client.ts keeps the app from starting underneath it.
// Plain ES5, so an old engine can still parse it.
(function () {
  var missing = [];
  function check(name, supported) {
    try {
      if (!supported()) missing.push(name);
    } catch (error) {
      missing.push(name);
    }
  }
  check("CSS color-mix()", function () { return CSS.supports("color", "color-mix(in srgb, red, blue)"); });
  check("CSS Custom Highlight API", function () { return typeof Highlight !== "undefined" && !!CSS.highlights; });
  check("CSS @scope", function () { return typeof CSSScopeRule !== "undefined"; });
  check("Promise.withResolvers", function () { return typeof Promise.withResolvers === "function"; });
  check("Element.checkVisibility", function () { return typeof Element.prototype.checkVisibility === "function"; });
  check("Popover API", function () { return typeof HTMLElement.prototype.showPopover === "function"; });
  check("ResizeObserver", function () { return typeof ResizeObserver !== "undefined"; });
  if (!missing.length) return;
  window.__noliUnsupportedWebView = missing;
  // Tell the native shell the UI won't start, so Quit and closing the window
  // stop its services and exit instead of waiting for draft storage the
  // never-mounted layout would report. A plain browser has no Tauri internals.
  try {
    var internals = window.__TAURI_INTERNALS__;
    if (internals && internals.invoke) internals.invoke("webview_unsupported", { missing: missing }).then(null, function () {});
  } catch (error) { /* The page still shows what to install. */ }

  function paragraph(text) {
    var element = document.createElement("p");
    element.textContent = text;
    return element;
  }
  function show() {
    var page = document.createElement("main");
    page.setAttribute("role", "alert");
    page.style.cssText = "box-sizing:border-box;max-width:600px;padding:64px 40px;font:14px/1.5 -apple-system,system-ui,sans-serif";
    var title = document.createElement("h1");
    title.style.cssText = "font-size:20px;margin:0 0 16px";
    title.textContent = "Noli needs a newer version of Safari";
    page.appendChild(title);
    page.appendChild(paragraph("Noli draws its window with the WebKit engine that Safari installs, and the copy on this Mac is too old for it."));
    page.appendChild(paragraph("On macOS 12 Monterey, open System Preferences › Software Update and install Safari 17.6. On a newer macOS, install the latest Safari or macOS update. Then quit and reopen Noli."));
    page.appendChild(paragraph("Missing: " + missing.join(", ") + "."));
    var root = document.querySelector(".app-root");
    if (root) root.parentNode.removeChild(root);
    document.body.appendChild(page);
  }
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", show);
  else show();
})();
