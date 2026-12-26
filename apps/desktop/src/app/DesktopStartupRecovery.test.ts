import { expect, it } from "@effect/vitest";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Queue from "effect/Queue";
import * as SubscriptionRef from "effect/SubscriptionRef";
import * as DesktopEnvironment from "./DesktopEnvironment.ts";
import * as DesktopState from "./DesktopState.ts";
import * as ElectronApp from "../electron/ElectronApp.ts";
import * as ElectronShell from "../electron/ElectronShell.ts";
import * as ElectronTheme from "../electron/ElectronTheme.ts";
import * as ElectronWindow from "../electron/ElectronWindow.ts";
import { listen } from "./DesktopStartupRecovery.ts";

it.effect.each([false, true])("shows a refusal after a crash (started: %s)", (started) =>
  Effect.scoped(
    Effect.gen(function* () {
      const mainSeen = yield* Deferred.make<void>();
      const closed = yield* Deferred.make<void>();
      const loaded = yield* Queue.unbounded<string>();
      const main = {
        isDestroyed: () => false,
        isVisible: () => true,
      } as unknown as Electron.BrowserWindow;
      const recovery = {
        isDestroyed: () => false,
        close: () => Deferred.doneUnsafe(closed, Effect.void),
        loadURL: (url: string) => {
          Queue.offerUnsafe(loaded, decodeURIComponent(url));
          return Promise.resolve();
        },
        once: () => {},
        webContents: { setWindowOpenHandler: () => {}, on: () => {} },
      } as unknown as Electron.BrowserWindow;
      const state = yield* DesktopState.DesktopState;
      if (started) yield* SubscriptionRef.set(state.primaryBackendStartup, { _tag: "Ready" });
      yield* listen.pipe(
        Effect.provide(
          Layer.mergeAll(
            Layer.succeed(DesktopEnvironment.DesktopEnvironment, {
              appVersion: "0.1.3",
              logDir: "/task/logs",
            } as DesktopEnvironment.DesktopEnvironment["Service"]),
            Layer.succeed(ElectronApp.ElectronApp, {
              on: () => Effect.void,
            } as unknown as ElectronApp.ElectronApp["Service"]),
            Layer.succeed(
              ElectronShell.ElectronShell,
              {} as ElectronShell.ElectronShell["Service"],
            ),
            Layer.succeed(ElectronTheme.ElectronTheme, {
              shouldUseDarkColors: Effect.succeed(false),
            } as ElectronTheme.ElectronTheme["Service"]),
            Layer.succeed(ElectronWindow.ElectronWindow, {
              main: Deferred.succeed(mainSeen, undefined).pipe(Effect.as(Option.some(main))),
              create: () => Effect.succeed(recovery),
              reveal: () => Effect.void,
            } as unknown as ElectronWindow.ElectronWindow["Service"]),
          ),
        ),
      );
      if (started) yield* Deferred.await(mainSeen);
      yield* SubscriptionRef.set(state.primaryBackendStartup, {
        _tag: "Failing",
        reason: "Server failed before readiness",
        kind: "generic",
        output: "Failure details",
      });
      if (!started) expect(yield* Queue.take(loaded)).toContain("Failure details");
      yield* SubscriptionRef.set(state.primaryBackendStartup, {
        _tag: "Failing",
        reason: "Server refused startup",
        kind: "incompatible-database",
        output: "Conflicting migration",
      });
      const html = yield* Queue.take(loaded);
      expect(html).toContain("Conflicting migration");
      expect(html).not.toContain("tries again");
      yield* SubscriptionRef.set(state.primaryBackendStartup, { _tag: "Ready" });
      yield* Deferred.await(closed);
    }),
  ).pipe(Effect.provide(DesktopState.layer)),
);
