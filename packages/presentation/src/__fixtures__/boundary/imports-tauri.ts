import { invoke } from "@tauri-apps/api/core";

export const call = (): Promise<unknown> => invoke("noop");
