import "./i18n/initializeI18n";
import React from "react";
import ReactDOM from "react-dom/client";

import "@fontsource-variable/inter";
import "@fontsource-variable/jetbrains-mono";
import "./index.css";

import { trackKeyboardLayout } from "@noli/shared/keyboardLayout";
import { isElectron } from "./env";
import { startAppServices } from "./appInit";
import { AppRoot } from "./AppRoot";
import { whenLocaleReady } from "./i18n/runtime";
import { chunkLoadState } from "./lib/chunkReloadGuard";
import { whenPairedMachinesShown } from "./mesh/launch";

const stopTrackingKeyboardLayout = trackKeyboardLayout();
import.meta.hot?.dispose(stopTrackingKeyboardLayout);

const router = startAppServices();

const initialRouteLoad = router.load();
if (isElectron) {
  // Preload the /_chat route chunk while Electron's root auth check waits on the local server.
  const chatRoute = router.routesById["/_chat"];
  const { matchedRoutes } = router.getMatchedRoutes(router.state.location.pathname);
  if (matchedRoutes.includes(chatRoute)) {
    void router.loadRouteChunk(chatRoute)?.catch(() => undefined);
  }
}

/**
 * Only the signed-in app shell waits for paired machines: not sign-in, /welcome, the snap-shot
 * setup a launch can resume, or a route that failed to load.
 */
function launchWaitsForPairedMachines(): boolean {
  const { location, matches } = router.state;
  return (
    matches.some((match) => match.routeId === "/_chat") &&
    !matches.some((match) => match.status === "error") &&
    location.pathname !== "/settings/snap-shot"
  );
}

/** The environment whose thread the launch opens, if it opens one. */
function launchOpensEnvironment(): string | undefined {
  const params: Readonly<Record<string, unknown>> = router.state.matches.at(-1)?.params ?? {};
  const opened = params.environmentId ?? params.viaEnvironmentId;
  return typeof opened === "string" ? opened : undefined;
}

// Chained so settings have usually hydrated; English resolves without a chunk load.
export const startup = initialRouteLoad
  .then(whenLocaleReady)
  .then(async () => {
    // Route chunk failures resolve router.load() and surface later through the error boundary.
    if (chunkLoadState.reloadScheduled) return;
    // The splash (inside #root) stays while paired machines' threads arrive, so the app opens
    // with them.
    const release = launchWaitsForPairedMachines()
      ? await whenPairedMachinesShown(launchOpensEnvironment())
      : undefined;
    if (!chunkLoadState.reloadScheduled) {
      ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
        <React.StrictMode>
          <AppRoot router={router} />
        </React.StrictMode>,
      );
    }
    release?.();
  })
  .catch((error: unknown) => {
    if (chunkLoadState.reloadScheduled) return;
    throw error;
  });
