import { type Terminal } from "@xterm/xterm";

export const rows = (terminal: Terminal): number => terminal.rows;
