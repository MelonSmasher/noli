import type { SvgNode } from "./svg";

/** Every Noli UI icon, in the desktop's declaration order. */
export const ICON_NAMES = [
  "laptop", "apple", "linux", "windows", "remote", "server", "folder", "book-open", "database", "folder-git", "link",
  "github", "gitlab", "plus", "refresh", "settle", "unsettle", "archive", "hard-drive", "restore", "trash",
  "terminal", "ghost", "gear", "chart", "pr", "branch", "warn", "up", "pause", "clock", "play", "x", "worktree",
  "cloud", "network", "shield", "chevron", "check", "search", "star", "star-filled", "list", "list-plus", "pencil",
  "grip", "tasks", "layers", "wand", "expand", "walk", "pi", "sort", "gauge", "brain", "sun", "moon", "monitor",
  "palette", "download", "chat", "cloud-off", "split", "maximize", "minimize", "slash", "question", "radio", "phone",
] as const;

export type IconName = (typeof ICON_NAMES)[number];

/** All icons share one 16×16 drawing box. */
export const ICON_VIEWBOX = "0 0 16 16";

/**
 * Icon glyphs: the children of a 16×16 `<svg>` that is stroked with
 * `currentColor` (1.3 wide, round caps and joins) and unfilled. Elements that
 * fill instead carry their own `fill`/`stroke` attributes.
 */
export const ICONS: { readonly [Name in IconName]: readonly SvgNode[] } = {
  laptop: [
    { tag: "rect", attrs: { x: "3", y: "3.5", width: "10", height: "7", rx: "1" } },
    { tag: "path", attrs: { d: "M1.5 12.5h13" } },
  ],
  apple: [
    { tag: "path", attrs: { d: "M8 5.2c-1-.9-3.6-1-4.3 1.4-.6 2 .4 4.6 1.7 5.8.8.7 1.4.4 2.6.1 1.2.3 1.8.6 2.6-.1.8-.8 1.4-2 1.6-2.7-1.4-.6-1.6-2.8-.2-3.6-.9-1.3-2.6-1.4-4-.9z" } },
    { tag: "path", attrs: { d: "M8 5c0-1.3.8-2.3 2-2.5" } },
  ],
  linux: [
    { tag: "g", attrs: { stroke: "none", fill: "currentColor" }, children: [
      { tag: "path", attrs: { "fill-rule": "evenodd", d: "M8 1c-2.15 0-3.15 1.65-3.15 3.75 0 1.05-.22 1.7-.9 2.65C3 8.7 2.25 10.15 2.45 11.5c.1.55.6.8 1.05.4l.8-.85c.12 1.4 1.45 2.55 3.7 2.55s3.58-1.15 3.7-2.55l.8.85c.45.4.95.15 1.05-.4.2-1.35-.55-2.8-1.5-4.1-.68-.95-.9-1.6-.9-2.65C11.15 2.65 10.15 1 8 1Zm-1.1 2.5c-.48 0-.78.48-.78 1.05s.3 1.05.78 1.05.78-.48.78-1.05-.3-1.05-.78-1.05Zm2.2 0c-.48 0-.78.48-.78 1.05s.3 1.05.78 1.05.78-.48.78-1.05-.3-1.05-.78-1.05ZM6.15 7c-.65.9-1.05 2.15-1.05 3.15 0 1.45.95 2.2 2.9 2.2s2.9-.75 2.9-2.2c0-1-.4-2.25-1.05-3.15L8 7.85Z" } },
      { tag: "ellipse", attrs: { cx: "7.05", cy: "4.7", rx: ".27", ry: ".43" } },
      { tag: "ellipse", attrs: { cx: "8.95", cy: "4.7", rx: ".27", ry: ".43" } },
      { tag: "path", attrs: { d: "M5.85 6.15 8 5.2l2.15.95L8 7.35Zm-1.45 5.2c-.4-.25-.75-.15-1 .2l-1.55 1.2c-.55.4-.5 1 .15 1.15l3.15.65c.65.15 1.1-.2.85-.75Zm7.2 0c.4-.25.75-.15 1 .2l1.55 1.2c.55.4.5 1-.15 1.15l-3.15.65c-.65.15-1.1-.2-.85-.75Z" } },
    ] },
  ],
  windows: [
    { tag: "path", attrs: { d: "m2 3 5-1v5.5H2zm6-1.2 6-1v6.7H8zM2 8.5h5V14l-5-1zm6 0h6v6.7l-6-1z", fill: "currentColor", stroke: "none" } },
  ],
  remote: [
    { tag: "rect", attrs: { x: "1.5", y: "2.5", width: "9", height: "7", rx: "1" } },
    { tag: "path", attrs: { d: "M6 9.5v3M3.5 12.5H8M9 11h5M12 9l2 2-2 2" } },
  ],
  server: [
    { tag: "rect", attrs: { x: "2", y: "2.5", width: "12", height: "4.5", rx: "1" } },
    { tag: "rect", attrs: { x: "2", y: "9", width: "12", height: "4.5", rx: "1" } },
    { tag: "path", attrs: { d: "M4.5 4.75h.01M4.5 11.25h.01" } },
  ],
  folder: [
    { tag: "path", attrs: { d: "M1.5 4.5a1 1 0 0 1 1-1h3.6l1.4 1.5h6a1 1 0 0 1 1 1v6.5a1 1 0 0 1-1 1h-11a1 1 0 0 1-1-1z" } },
  ],
  "book-open": [
    { tag: "path", attrs: { d: "M8 4c-1.75-1.25-4-1.5-6.5-1v10c2.5-.5 4.75-.25 6.5 1 1.75-1.25 4-1.5 6.5-1V3c-2.5-.5-4.75-.25-6.5 1zM8 4v10" } },
  ],
  database: [
    { tag: "ellipse", attrs: { cx: "8", cy: "3.5", rx: "5.5", ry: "2" } },
    { tag: "path", attrs: { d: "M2.5 3.5v9c0 1.1 2.46 2 5.5 2s5.5-.9 5.5-2v-9M2.5 8c0 1.1 2.46 2 5.5 2s5.5-.9 5.5-2" } },
  ],
  "folder-git": [
    { tag: "path", attrs: { d: "M1.5 4.5a1 1 0 0 1 1-1h3.6l1.4 1.5h6a1 1 0 0 1 1 1v6.5a1 1 0 0 1-1 1h-11a1 1 0 0 1-1-1z" } },
    { tag: "circle", attrs: { cx: "8", cy: "9.25", r: "1.4" } },
  ],
  link: [
    { tag: "path", attrs: { d: "M6.5 9.5a2.5 2.5 0 0 0 3.5 0l2.5-2.5a2.5 2.5 0 0 0-3.5-3.5l-.75.75" } },
    { tag: "path", attrs: { d: "M9.5 6.5a2.5 2.5 0 0 0-3.5 0L3.5 9a2.5 2.5 0 0 0 3.5 3.5l.75-.75" } },
  ],
  github: [
    { tag: "path", attrs: { d: "M6 13.5c-3 .9-3-1.5-4.2-1.8M10 15v-2.3c0-.7.1-1.1-.3-1.5 2-.2 4-1 4-4.4a3.4 3.4 0 0 0-.9-2.4 3.2 3.2 0 0 0-.1-2.4s-.7-.2-2.4.9a8.2 8.2 0 0 0-4.4 0C4.3 1.8 3.6 2 3.6 2a3.2 3.2 0 0 0-.1 2.4 3.4 3.4 0 0 0-.9 2.4c0 3.4 2 4.2 4 4.4-.4.4-.4.8-.3 1.5V15" } },
  ],
  gitlab: [
    { tag: "path", attrs: { d: "m8 14.5-6.3-4.6a.5.5 0 0 1-.2-.6l1.1-3.4L4.8 1.7a.3.3 0 0 1 .5 0l1.4 4.2h2.6l1.4-4.2a.3.3 0 0 1 .5 0l2.2 4.2 1.1 3.4a.5.5 0 0 1-.2.6z" } },
  ],
  plus: [
    { tag: "path", attrs: { d: "M8 3v10M3 8h10" } },
  ],
  refresh: [
    { tag: "path", attrs: { d: "M13 7.5A5 5 0 1 0 11.5 11" } },
    { tag: "path", attrs: { d: "M13.5 3.5v4h-4" } },
  ],
  settle: [
    { tag: "circle", attrs: { cx: "8", cy: "8", r: "5.75" } },
    { tag: "path", attrs: { d: "m5.5 8.2 1.7 1.7 3.3-3.6" } },
  ],
  unsettle: [
    { tag: "path", attrs: { d: "m5.5 2.5-3 3 3 3M2.5 5.5h6a4 4 0 0 1 0 8h-3" } },
  ],
  archive: [
    { tag: "rect", attrs: { x: "1.75", y: "2.75", width: "12.5", height: "3", rx: ".75" } },
    { tag: "path", attrs: { d: "M3 5.75v6.5a1 1 0 0 0 1 1h8a1 1 0 0 0 1-1v-6.5M6.5 8.5h3" } },
  ],
  "hard-drive": [
    { tag: "path", attrs: { d: "M1.75 9 3.5 3.75h9L14.25 9" } },
    { tag: "rect", attrs: { x: "1.75", y: "9", width: "12.5", height: "4", rx: "1" } },
    { tag: "path", attrs: { d: "M10.5 11h.01M12.25 11h.01" } },
  ],
  restore: [
    { tag: "rect", attrs: { x: "1.75", y: "2.75", width: "12.5", height: "3", rx: ".75" } },
    { tag: "path", attrs: { d: "M3 5.75v6.5a1 1 0 0 0 1 1h8a1 1 0 0 0 1-1v-6.5M8 12V8M6.25 9.75 8 8l1.75 1.75" } },
  ],
  trash: [
    { tag: "path", attrs: { d: "M2.5 4.5h11M6 4.5v-2h4v2M4 4.5l.5 9h7l.5-9M6.5 7v4M9.5 7v4" } },
  ],
  terminal: [
    { tag: "rect", attrs: { x: "1.75", y: "2.75", width: "12.5", height: "10.5", rx: "1.5" } },
    { tag: "path", attrs: { d: "m4.25 5.5 2.5 2.5-2.5 2.5M8.5 10.5h3" } },
  ],
  ghost: [
    { tag: "path", attrs: { d: "M3 13.5V7a5 5 0 0 1 10 0v6.5l-2-1.5-1.5 1.5L8 12l-1.5 1.5L5 12z" } },
    { tag: "circle", attrs: { cx: "6", cy: "7", r: ".7", fill: "currentColor", stroke: "none" } },
    { tag: "circle", attrs: { cx: "10", cy: "7", r: ".7", fill: "currentColor", stroke: "none" } },
  ],
  /** Lucide `settings` (ISC, Copyright (c) 2026 Lucide Icons and Contributors; licence in brand/LICENSE), scaled from its 24×24 grid. */
  gear: [
    { tag: "g", attrs: { transform: "scale(.6666667)" }, children: [
      { tag: "path", attrs: { d: "M9.671 4.136a2.34 2.34 0 0 1 4.659 0 2.34 2.34 0 0 0 3.319 1.915 2.34 2.34 0 0 1 2.33 4.033 2.34 2.34 0 0 0 0 3.831 2.34 2.34 0 0 1-2.33 4.033 2.34 2.34 0 0 0-3.319 1.915 2.34 2.34 0 0 1-4.659 0 2.34 2.34 0 0 0-3.32-1.915 2.34 2.34 0 0 1-2.33-4.033 2.34 2.34 0 0 0 0-3.831 2.34 2.34 0 0 1 2.33-4.033 2.34 2.34 0 0 0 3.32-1.915" } },
      { tag: "circle", attrs: { cx: "12", cy: "12", r: "3" } },
    ] },
  ],
  chart: [
    { tag: "path", attrs: { d: "M2 2v12h12M5 10V7M9 10V4M13 10V2" } },
  ],
  pr: [
    { tag: "circle", attrs: { cx: "4", cy: "3.5", r: "1.5" } },
    { tag: "circle", attrs: { cx: "4", cy: "12.5", r: "1.5" } },
    { tag: "circle", attrs: { cx: "12", cy: "12.5", r: "1.5" } },
    { tag: "path", attrs: { d: "M4 5v6M12 11V6a2 2 0 0 0-2-2H7.5M9 2.5 7.5 4 9 5.5" } },
  ],
  branch: [
    { tag: "circle", attrs: { cx: "4.5", cy: "3.5", r: "1.5" } },
    { tag: "circle", attrs: { cx: "4.5", cy: "12.5", r: "1.5" } },
    { tag: "circle", attrs: { cx: "11.5", cy: "5", r: "1.5" } },
    { tag: "path", attrs: { d: "M4.5 5v6M11.5 6.5c0 2.5-4 2.5-6.5 4.5" } },
  ],
  warn: [
    { tag: "path", attrs: { d: "M8 2 1.5 13.5h13z" } },
    { tag: "path", attrs: { d: "M8 6.5v3M8 11.5h.01" } },
  ],
  up: [
    { tag: "path", attrs: { d: "M8 13V3M4 7l4-4 4 4" } },
  ],
  pause: [
    { tag: "path", attrs: { d: "M6 4v8M10 4v8" } },
  ],
  clock: [
    { tag: "circle", attrs: { cx: "8", cy: "8", r: "5.75" } },
    { tag: "path", attrs: { d: "M8 4.5V8l2.5 1.5" } },
  ],
  play: [
    { tag: "path", attrs: { d: "m5.5 3.5 7 4.5-7 4.5z" } },
  ],
  x: [
    { tag: "path", attrs: { d: "m4 4 8 8M12 4l-8 8" } },
  ],
  worktree: [
    { tag: "path", attrs: { d: "M8 1.75 4.5 6h2L3 10.5h10L9.5 6h2zM8 10.5v3.75M5.5 14.25h5" } },
  ],
  cloud: [
    { tag: "path", attrs: { d: "M4.5 12.5a3 3 0 0 1-.4-6A4 4 0 0 1 11.8 6a3.25 3.25 0 0 1 .2 6.5z" } },
  ],
  network: [
    { tag: "path", attrs: { d: "M7 4.5 4 10M9 4.5l3 5.5M5 11.5h6" } },
    { tag: "circle", attrs: { cx: "8", cy: "3", r: "2" } },
    { tag: "circle", attrs: { cx: "3", cy: "11.5", r: "2" } },
    { tag: "circle", attrs: { cx: "13", cy: "11.5", r: "2" } },
  ],
  shield: [
    { tag: "path", attrs: { d: "M8 1.75 13 3.5v4c0 3.1-2.1 5.6-5 6.75-2.9-1.15-5-3.65-5-6.75v-4z" } },
  ],
  chevron: [
    { tag: "path", attrs: { d: "m4.5 6.25 3.5 3.5 3.5-3.5" } },
  ],
  check: [
    { tag: "path", attrs: { d: "m3.5 8.5 3 3 6-7" } },
  ],
  search: [
    { tag: "circle", attrs: { cx: "7", cy: "7", r: "4.25" } },
    { tag: "path", attrs: { d: "m10.25 10.25 3.25 3.25" } },
  ],
  star: [
    { tag: "path", attrs: { d: "m8 1.75 1.9 3.9 4.3.6-3.1 3 .75 4.25L8 11.5l-3.85 2 .75-4.25-3.1-3 4.3-.6z", fill: "none" } },
  ],
  "star-filled": [
    { tag: "path", attrs: { d: "m8 1.75 1.9 3.9 4.3.6-3.1 3 .75 4.25L8 11.5l-3.85 2 .75-4.25-3.1-3 4.3-.6z", fill: "currentColor" } },
  ],
  list: [
    { tag: "path", attrs: { d: "M5.5 4h8M5.5 8h8M5.5 12h8M2.5 4h.01M2.5 8h.01M2.5 12h.01" } },
  ],
  "list-plus": [
    { tag: "path", attrs: { d: "M2 3h9M2 7h9M2 11h5M12 9v6M9 12h6" } },
  ],
  pencil: [
    { tag: "path", attrs: { d: "m10.5 2.5 3 3-8 8-4 1 1-4zM9 4l3 3" } },
  ],
  grip: [
    { tag: "path", attrs: { d: "M5.5 3h.01M10.5 3h.01M5.5 8h.01M10.5 8h.01M5.5 13h.01M10.5 13h.01", "stroke-width": "2.5" } },
  ],
  tasks: [
    { tag: "rect", attrs: { x: "3.25", y: "2.5", width: "9.5", height: "12", rx: "1.5" } },
    { tag: "path", attrs: { d: "M6 1.75h4v1.75H6zM5.75 9l1.5 1.5 3-3" } },
  ],
  layers: [
    { tag: "path", attrs: { d: "M8 1.75 14.25 5 8 8.25 1.75 5z" } },
    { tag: "path", attrs: { d: "m1.75 8 6.25 3.25L14.25 8M1.75 11 8 14.25 14.25 11" } },
  ],
  wand: [
    { tag: "path", attrs: { d: "m3 13 7-7 2 2-7 7zM11 2v3M9.5 3.5h3M3 4v3M1.5 5.5h3M13 11v3M11.5 12.5h3" } },
  ],
  expand: [
    { tag: "path", attrs: { d: "M2.5 6V2.5H6M10 2.5h3.5V6M13.5 10v3.5H10M6 13.5H2.5V10M2.5 2.5l11 11M13.5 2.5l-11 11" } },
  ],
  walk: [
    { tag: "circle", attrs: { cx: "9", cy: "2.5", r: "1.25" } },
    { tag: "path", attrs: { d: "m6 14 2-4 2 1.5V14M8 10 7 6l-2 2H3.5M7 6l2-1 2 3h2" } },
  ],
  pi: [
    { tag: "path", attrs: { d: "M2 5h12M5.5 5v4.5c0 1.5-.5 2.5-1.5 3M10.5 5v6a1.5 1.5 0 0 0 2.5 1" } },
  ],
  sort: [
    { tag: "path", attrs: { d: "M4.5 2.5v11M2 11l2.5 2.5L7 11M9 4h5M9 8h3.5M9 12h2" } },
  ],
  gauge: [
    { tag: "path", attrs: { d: "M2.25 11.5a5.75 5.75 0 1 1 11.5 0" } },
    { tag: "path", attrs: { d: "m8 11.5 2.75-3.5M4.25 11.5h.01M11.75 11.5h.01" } },
  ],
  brain: [
    { tag: "path", attrs: { d: "M8 3.5a2 2 0 0 0-3.9-.6 2.5 2.5 0 0 0-2.2 3.8 3 3 0 0 0 .6 5.3A2.5 2.5 0 0 0 8 13V3.5Zm0 0a2 2 0 0 1 3.9-.6 2.5 2.5 0 0 1 2.2 3.8 3 3 0 0 1-.6 5.3A2.5 2.5 0 0 1 8 13" } },
    { tag: "path", attrs: { d: "M4.1 2.9v1.6M11.9 2.9v1.6M3 7a2 2 0 0 1 2 2M13 7a2 2 0 0 0-2 2M5.5 11.5A2.5 2.5 0 0 0 8 9a2.5 2.5 0 0 0 2.5 2.5" } },
  ],
  sun: [
    { tag: "circle", attrs: { cx: "8", cy: "8", r: "2.75" } },
    { tag: "path", attrs: { d: "M8 1.5v1.25M8 13.25v1.25M1.5 8h1.25M13.25 8h1.25M3.4 3.4l.9.9M11.7 11.7l.9.9M3.4 12.6l.9-.9M11.7 4.3l.9-.9" } },
  ],
  moon: [
    { tag: "path", attrs: { d: "M13.5 9.5A5.75 5.75 0 0 1 6.5 2.5a5.75 5.75 0 1 0 7 7z" } },
  ],
  monitor: [
    { tag: "rect", attrs: { x: "1.75", y: "2.5", width: "12.5", height: "8.5", rx: "1" } },
    { tag: "path", attrs: { d: "M5.5 13.75h5M8 11v2.75" } },
  ],
  palette: [
    { tag: "path", attrs: { d: "M8 1.75a6.25 6.25 0 0 0 0 12.5c.9 0 1.3-.6 1.3-1.2 0-.8-.6-1.1-.6-1.8 0-.7.5-1.2 1.2-1.2h1.5a3.35 3.35 0 0 0 2.85-3.3C14.25 4.1 11.4 1.75 8 1.75z" } },
    { tag: "path", attrs: { d: "M4.75 7.25h.01M6.5 4.75h.01M9.5 4.75h.01" } },
  ],
  download: [
    { tag: "path", attrs: { d: "M8 2.5v8M4.75 7.5 8 10.75l3.25-3.25M2.75 13.5h10.5" } },
  ],
  chat: [
    { tag: "path", attrs: { d: "M8 2.25c3.3 0 5.75 2.2 5.75 5s-2.45 5-5.75 5c-.8 0-1.55-.13-2.25-.37L2.75 13.25l.9-2.6A4.7 4.7 0 0 1 2.25 7.25c0-2.8 2.45-5 5.75-5z" } },
  ],
  "cloud-off": [
    { tag: "path", attrs: { d: "M6.2 4.2A4 4 0 0 1 11.8 6a3.25 3.25 0 0 1 2.1 5.6M10.5 12.5H4.5a3 3 0 0 1-.4-6 4 4 0 0 1 .5-1.5M2 2l12 12" } },
  ],
  split: [
    { tag: "rect", attrs: { x: "1.75", y: "2.75", width: "12.5", height: "10.5", rx: "1.5" } },
    { tag: "path", attrs: { d: "M8 2.75v10.5" } },
  ],
  maximize: [
    { tag: "path", attrs: { d: "M3.5 10.5 8 6l4.5 4.5" } },
  ],
  minimize: [
    { tag: "path", attrs: { d: "M3.5 5.5 8 10l4.5-4.5" } },
  ],
  // Status glyphs (#315): denied, cancelled or expired; and an unknown outcome.
  slash: [
    { tag: "circle", attrs: { cx: "8", cy: "8", r: "5.75" } },
    { tag: "path", attrs: { d: "m3.95 12.05 8.1-8.1" } },
  ],
  question: [
    { tag: "circle", attrs: { cx: "8", cy: "8", r: "5.75" } },
    { tag: "path", attrs: { d: "M6.25 6.4a1.8 1.8 0 0 1 3.5.6c0 1.2-1.75 1.45-1.75 2.6M8 11.5h.01" } },
  ],
  // The desktop rail's radio button (stopped; playback shows a waveform instead).
  radio: [
    { tag: "path", attrs: { d: "m3 5 9-3M9 8h3M9 10h3M4 12h8" } },
    { tag: "rect", attrs: { x: "2", y: "5", width: "12", height: "9", rx: "1.5" } },
    { tag: "circle", attrs: { cx: "5.5", cy: "9.5", r: "1.5" } },
  ],
  // A controller-only Noli Mobile phone or tablet in device lists (noli#325).
  phone: [
    { tag: "rect", attrs: { x: "4.25", y: "1.75", width: "7.5", height: "12.5", rx: "1.5" } },
    { tag: "path", attrs: { d: "M7 11.75h2" } },
  ],
};
