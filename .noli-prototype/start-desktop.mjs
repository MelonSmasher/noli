// Starts the built desktop app the way apps/desktop/scripts/start-electron.mjs does, plus a
// loopback DevTools port so the end-to-end check can read and drive the real window.
import * as NodeChildProcess from "node:child_process";

import {
  desktopDir,
  resolveElectronLaunchCommand,
} from "../apps/desktop/scripts/electron-launcher.mjs";

const childEnv = { ...process.env };
delete childEnv.ELECTRON_RUN_AS_NODE;
const command = resolveElectronLaunchCommand([
  `--remote-debugging-port=${process.env.NOLI_DESKTOP_DEBUG_PORT ?? "9347"}`,
  "dist-electron/main.cjs",
]);
const child = NodeChildProcess.spawn(command.electronPath, command.args, {
  stdio: "inherit",
  cwd: desktopDir,
  env: childEnv,
});
for (const signal of ["SIGINT", "SIGTERM", "SIGHUP"]) process.on(signal, () => child.kill(signal));
child.on("exit", (code) => process.exit(code ?? 0));
