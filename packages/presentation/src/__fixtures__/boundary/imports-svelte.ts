import { tick } from "svelte";

export const settle = (): Promise<void> => tick();
