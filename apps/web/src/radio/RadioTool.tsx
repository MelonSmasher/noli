// Adapted from NousResearch/hermes-agent desktop radio (MIT). See LICENSE.hermes-agent.
import { T, useGT } from "gt-react";
import {
  ExternalLinkIcon,
  PauseIcon,
  PinIcon,
  PlayIcon,
  RadioIcon,
  SkipForwardIcon,
  Volume2Icon,
  VolumeXIcon,
  XIcon,
} from "lucide-react";
import { useEffect, useState, useSyncExternalStore } from "react";

import { useMediaQuery } from "~/hooks/useMediaQuery";
import { getDocumentActivity, subscribeDocumentActivity } from "~/lib/documentActivity";
import { cn } from "~/lib/utils";
import { readLocalApi } from "~/localApi";
import { BRAILLE_CELL, ICON_DOT_RADIUS, brailleDots } from "@noli/shared/brand/braille";
import { BrailleMeter } from "../components/motion/BrailleMeter";

import { Button } from "../components/ui/button";
import { Input } from "../components/ui/input";
import { Popover, PopoverClose, PopoverPopup, PopoverTrigger } from "../components/ui/popover";
import { SharedTooltipTrigger } from "../components/ui/shared-tooltip";
import { SidebarMenuButton, SidebarMenuItem, useSidebarVisibility } from "../components/ui/sidebar";
import {
  brailleTrace,
  fetchJson,
  PRESETS,
  resolveArtist,
  sameStation,
  searchStations,
  trackCredit,
  uniqueStations,
  type Station,
} from "./core";
import { artistLookup, radioNetwork, type RadioPlayer, type RadioStatus } from "./player";
import { radioStorage, useRadio, type RadioView } from "./state";

const FRAME_MS = 84;
const NOW_PLAYING_MS = 25_000;
const SEARCH_DEBOUNCE_MS = 350;
const ARTIST_TTL_MS = 86_400_000;
const SCOPE_SAMPLES = 72;
const MINI_SAMPLES = 8;
const FLAT_SCOPE = brailleTrace(Array.from<number>({ length: SCOPE_SAMPLES }).fill(0));
const FLAT_MINI = brailleTrace(Array.from<number>({ length: MINI_SAMPLES }).fill(0), 1);
// Only these presets publish an Icecast status page with the current track.
const NOW_PLAYING_ENDPOINTS: Readonly<Record<string, string>> = {
  "stream.nightride.fm": "https://stream.nightride.fm/status-json.xsl",
  "media01.gamingnow.net": "https://media01.gamingnow.net:8010/status-json.xsl",
};

type NowPlaying = {
  readonly url: string;
  readonly artist: string;
  readonly title: string;
  readonly artistUrl: string | null;
};
type StationSearch = {
  readonly query: string;
  readonly stations: readonly Station[];
  readonly failed: boolean;
};

function openLink(url: string) {
  const api = readLocalApi();
  if (!api) return;
  void api.shell.openExternal(url).catch(() => undefined);
}

function cachedArtist(value: unknown): { at: number; href: string | null } | null {
  if (typeof value !== "object" || value === null) return null;
  const entry: { at?: unknown; href?: unknown } = value;
  return typeof entry.at === "number" && (entry.href === null || typeof entry.href === "string")
    ? { at: entry.at, href: entry.href }
    : null;
}

export function RadioTool() {
  const view = useRadio();
  return view ? <RadioToolButton view={view} /> : null;
}

function RadioToolButton({ view }: { view: RadioView }) {
  const gt = useGT();
  const [open, setOpen] = useState(false);
  const pageVisible = useSyncExternalStore(
    subscribeDocumentActivity,
    () => getDocumentActivity().visible,
  );
  const reducedMotion = useMediaQuery("(prefers-reduced-motion: reduce)");
  const sidebarShown = useSidebarVisibility();
  const { state } = view;
  const live = state.status === "live";
  const activityOnly = state.meterMode === "activity";
  const drawing = live && !activityOnly && pageVisible && sidebarShown && !reducedMotion;
  const tooltip = open
    ? gt`Close radio (Esc)`
    : live
      ? gt`Radio: ${{ station: state.station.name }}`
      : gt`Radio`;
  return (
    <SidebarMenuItem className="shrink-0">
      <Popover open={open} onOpenChange={setOpen}>
        <SharedTooltipTrigger render={<span className="flex" />} label={tooltip}>
          <PopoverTrigger
            render={
              <SidebarMenuButton aria-label={live ? gt`Radio, playing` : gt`Radio`} size="icon" />
            }
          >
            {live ? (
              <span
                aria-hidden
                className="flex items-center font-chrome text-3xs leading-none text-(--instrument-lit-ink)"
              >
                {activityOnly ? (
                  "LIVE"
                ) : (
                  <span className="text-(--instrument-lit)">
                    <MiniTrace player={view.player} drawing={drawing} />
                  </span>
                )}
              </span>
            ) : (
              <RadioIcon />
            )}
          </PopoverTrigger>
        </SharedTooltipTrigger>
        <PopoverPopup
          side="top"
          align="start"
          padding="compact"
          aria-label={gt`Radio station picker`}
        >
          <RadioPicker view={view} drawing={open && drawing} pageVisible={pageVisible} />
        </PopoverPopup>
      </Popover>
    </SidebarMenuItem>
  );
}

/** The last `depth` traces of the live stream, oldest first; empty while not drawing. */
function useTraces(
  player: RadioPlayer,
  drawing: boolean,
  samples: number,
  rows: number,
  depth: number,
): readonly TraceFrame[] {
  const [traces, setTraces] = useState<readonly TraceFrame[]>([]);
  // oxlint-disable-next-line noli/no-unreasoned-state-sync -- samples the live audio analyser while the trace is on screen
  useEffect(() => {
    if (!drawing) return;
    // Display only: scale by a slowly decaying peak so quiet streams still fill the scope.
    const scope = { sequence: 0, peak: 0.05 };
    const timer = setInterval(() => {
      const wave = player.waveform(samples);
      scope.peak = Math.max(0.05, scope.peak * 0.97, ...wave.map(Math.abs));
      const scaled = wave.map((value) => (value / scope.peak) * 0.9);
      scope.sequence += 1;
      const frame = { id: scope.sequence, cells: brailleTrace(scaled, rows) };
      setTraces((previous) => [...previous.slice(previous.length - depth + 1), frame]);
    }, FRAME_MS);
    return () => {
      clearInterval(timer);
      // Resuming starts from a flat trace, not the last station's frames.
      setTraces([]);
    };
  }, [player, drawing, samples, rows, depth]);
  return drawing ? traces : [];
}

/** One sampled trace; the id keeps a frame's drawing in place while it ages. */
type TraceFrame = { readonly id: number; readonly cells: readonly string[] };

/** Braille cells drawn as dots from the shared cell, `width` cells to a row (never a font). */
function TraceDots({
  cells,
  width,
  rows,
  dotRadius = BRAILLE_CELL.radius,
  className,
}: {
  cells: readonly string[];
  width: number;
  rows: number;
  dotRadius?: number;
  className?: string;
}) {
  // One path of circle arcs per trace, so a new frame is one attribute update, not new nodes.
  const d = cells
    .flatMap((cell, index) =>
      brailleDots(cell).map(({ cx, cy }) => {
        const x = (index % width) * BRAILLE_CELL.width + cx - dotRadius;
        const y = Math.floor(index / width) * BRAILLE_CELL.height + cy;
        return `M${x} ${y}a${dotRadius} ${dotRadius} 0 1 0 ${dotRadius * 2} 0a${dotRadius} ${dotRadius} 0 1 0 ${-dotRadius * 2} 0`;
      }),
    )
    .join("");
  return (
    <svg
      aria-hidden
      viewBox={`0 0 ${width * BRAILLE_CELL.width} ${rows * BRAILLE_CELL.height}`}
      fill="currentColor"
      className={className}
    >
      <path d={d} />
    </svg>
  );
}

function MiniTrace({ player, drawing }: { player: RadioPlayer; drawing: boolean }) {
  const trace = useTraces(player, drawing, MINI_SAMPLES, 1, 1).at(-1)?.cells ?? FLAT_MINI;
  return <TraceDots cells={trace} width={MINI_SAMPLES / 2} rows={1} className="h-3.5 w-8" />;
}

const SCOPE_OPACITY = ["opacity-[0.12]", "opacity-[0.28]", ""];

function Scope({
  player,
  drawing,
  lit,
}: {
  player: RadioPlayer;
  drawing: boolean;
  /** Live: a still frame (reduced motion) stays lit; dim only when nothing plays. */
  lit: boolean;
}) {
  const traces = useTraces(player, drawing, SCOPE_SAMPLES, 2, SCOPE_OPACITY.length);
  const shown = traces.length ? traces : [{ id: -1, cells: FLAT_SCOPE }];
  const width = SCOPE_SAMPLES / 2;
  return (
    <div
      aria-hidden
      className={cn(
        "relative h-8",
        traces.length || lit ? "text-(--instrument-lit)" : "text-(--instrument-dim)",
      )}
    >
      {shown.map((trace, index) => (
        <TraceDots
          key={trace.id}
          cells={trace.cells}
          width={width}
          rows={2}
          dotRadius={ICON_DOT_RADIUS}
          className={cn(
            "absolute inset-0 size-full",
            SCOPE_OPACITY[SCOPE_OPACITY.length - shown.length + index],
          )}
        />
      ))}
    </div>
  );
}

function RadioPicker({
  view,
  drawing,
  pageVisible,
}: {
  view: RadioView;
  drawing: boolean;
  pageVisible: boolean;
}) {
  const gt = useGT();
  const { player, state } = view;
  const [query, setQuery] = useState("");
  const [search, setSearch] = useState<StationSearch | null>(null);
  const [nowPlaying, setNowPlaying] = useState<NowPlaying | null>(null);
  const text = query.trim();
  const live = state.status === "live";

  // oxlint-disable-next-line noli/no-unreasoned-state-sync -- searches the Radio Browser directory after typing pauses
  useEffect(() => {
    if (text.length < 2) return;
    const controller = new AbortController();
    const timer = setTimeout(() => {
      searchStations(text, controller.signal, radioNetwork).then(
        (stations) => setSearch({ query: text, stations, failed: false }),
        () => {
          if (!controller.signal.aborted) setSearch({ query: text, stations: [], failed: true });
        },
      );
    }, SEARCH_DEBOUNCE_MS);
    return () => {
      clearTimeout(timer);
      controller.abort();
    };
  }, [text]);

  const stationUrl = state.station.url;
  // oxlint-disable-next-line noli/no-unreasoned-state-sync -- polls the station's Icecast status for the current track while the picker is visible
  useEffect(() => {
    const endpoint =
      live && pageVisible ? NOW_PLAYING_ENDPOINTS[new URL(stationUrl).hostname] : undefined;
    if (!endpoint) return;
    const streamPath = new URL(stationUrl).pathname;
    const controller = new AbortController();
    const update = async () => {
      try {
        const data = (await fetchJson(endpoint, controller.signal, radioNetwork)) as {
          icestats?: { source?: unknown };
        };
        const sources = data.icestats?.source;
        const source = (Array.isArray(sources) ? sources : sources ? [sources] : []).find(
          (item: unknown) =>
            typeof item === "object" &&
            item !== null &&
            "listenurl" in item &&
            typeof item.listenurl === "string" &&
            item.listenurl.endsWith(streamPath),
        );
        if (controller.signal.aborted) return;
        const credit = trackCredit(source);
        setNowPlaying({ url: stationUrl, ...credit, artistUrl: null });
        if (!credit.artist) return;
        const cached = cachedArtist(radioStorage.get(`artist.${credit.artist}`, null));
        let artistUrl = cached?.href ?? null;
        if (!cached || Date.now() - cached.at >= ARTIST_TTL_MS) {
          artistUrl = await resolveArtist(
            credit.artist,
            controller.signal,
            artistLookup(radioStorage),
          );
          radioStorage.set(`artist.${credit.artist}`, { at: Date.now(), href: artistUrl });
        }
        if (!controller.signal.aborted) setNowPlaying({ url: stationUrl, ...credit, artistUrl });
      } catch {
        // Track credits are optional; playback does not depend on them.
      }
    };
    void update();
    const timer = setInterval(update, NOW_PLAYING_MS);
    return () => {
      controller.abort();
      clearInterval(timer);
    };
  }, [stationUrl, live, pageVisible]);

  const searched = text.length >= 2 && search?.query === text ? search : null;
  const searching = text.length >= 2 && searched === null;
  const needle = text.toLowerCase();
  const stations = uniqueStations([
    ...state.favorites,
    ...PRESETS,
    ...(searched?.stations ?? []),
  ]).filter((station) =>
    [station.name, station.description, station.provider].some((value) =>
      value?.toLowerCase().includes(needle),
    ),
  );
  const active = live || state.status === "connecting";
  const credit = live && nowPlaying?.url === state.station.url ? nowPlaying : null;
  const homepage = state.station.homepage;
  const statusLabels: Record<RadioStatus, string> = {
    paused: gt`Paused`,
    connecting: gt`Connecting…`,
    live: gt`Live`,
    error: gt`Stream unavailable. Try again or choose another station.`,
    elsewhere: gt`Paused, playing in another window`,
  };

  return (
    <div className="flex h-[26rem] w-[20rem] max-w-full flex-col gap-2 text-xs">
      <div className="flex items-center justify-between">
        <strong className="font-chrome text-chrome">
          <T>Radio</T>
        </strong>
        <PopoverClose
          render={<Button variant="ghost" size="icon-xs" aria-label={gt`Close radio picker`} />}
        >
          <XIcon />
        </PopoverClose>
      </div>
      <div data-radio-vfd="" data-live={live || undefined} data-status={state.status}>
        <p data-radio-vfd-station="" className="truncate">
          {state.station.provider &&
          !state.station.name.toLowerCase().includes(state.station.provider.toLowerCase())
            ? `${state.station.provider} · `
            : ""}
          {state.station.name}
        </p>
        <p role="status" data-radio-vfd-status="" className="flex items-start gap-1.5">
          <span aria-hidden data-radio-vfd-lamp="" />
          {statusLabels[state.status]}
        </p>
      </div>
      <Scope player={player} drawing={drawing} lit={live && state.meterMode !== "activity"} />
      <p
        role="status"
        className="flex h-4 min-w-0 items-center gap-1 truncate whitespace-nowrap font-chrome text-2xs"
      >
        {live && state.meterMode === "activity" ? (
          <T>Visualizer unavailable</T>
        ) : credit?.title ? (
          <>
            {credit.artist ? (
              credit.artistUrl ? (
                <button
                  type="button"
                  className="min-w-0 max-w-1/2 cursor-pointer truncate text-(--instrument-lit-ink) underline-offset-2 hover:underline"
                  onClick={() => credit.artistUrl && openLink(credit.artistUrl)}
                >
                  {credit.artist} ↗
                </button>
              ) : (
                <span className="min-w-0 max-w-1/2 truncate">{credit.artist}</span>
              )
            ) : null}
            {credit.artist ? <span aria-hidden>·</span> : null}
            <span className="truncate">{credit.title}</span>
          </>
        ) : (
          // The readout above announces the status; this line names the stream's host.
          <span className="truncate text-muted-foreground">
            {new URL(state.station.url).hostname}
          </span>
        )}
      </p>
      <Input
        size="sm"
        type="search"
        value={query}
        onChange={(event) => setQuery(event.currentTarget.value)}
        aria-label={gt`Find a station`}
        placeholder={gt`Find a station…`}
      />
      <div data-radio-list="" className="min-h-0 flex-1 overflow-y-auto">
        {stations.map((station) => {
          const selected = sameStation(station, state.station);
          const pinned = state.favorites.some((item) => sameStation(item, station));
          return (
            <div
              key={station.id}
              data-radio-row=""
              data-selected={selected || undefined}
              className={cn(
                "flex items-center gap-1 border-b border-border/60 pe-1 last:border-b-0",
                selected &&
                  "rounded-sm border-transparent bg-(--instrument-lit) text-(--instrument-lit-foreground)",
              )}
            >
              <button
                type="button"
                className={cn(
                  "min-w-0 flex-1 rounded-sm px-2 py-0.5 text-left",
                  !selected && "hover:bg-accent",
                )}
                aria-current={selected || undefined}
                aria-label={gt`Play station: ${{ name: station.name }}`}
                onClick={() => (selected ? player.toggle() : void player.play(station))}
              >
                <span className="block truncate font-chrome text-chrome leading-4 font-semibold">
                  {station.name}
                </span>
                <span
                  className={cn(
                    "block truncate font-chrome text-3xs leading-3",
                    !selected && "text-muted-foreground",
                  )}
                >
                  {station.description || station.provider}
                </span>
              </button>
              <Button
                variant="ghost"
                size="icon-xs"
                aria-label={gt`Pin station: ${{ name: station.name }}`}
                aria-pressed={pinned}
                onClick={() => player.favorite(station)}
              >
                <PinIcon
                  // Pinned reads as a filled pin, not only a colour.
                  fill={pinned ? "currentColor" : "none"}
                  className={cn(
                    selected
                      ? "text-current"
                      : pinned
                        ? "text-(--instrument-lit-ink)"
                        : "text-muted-foreground",
                  )}
                />
              </Button>
            </div>
          );
        })}
        {searching ? (
          <p role="status" className="px-2 py-1 text-muted-foreground">
            <T>Searching stations…</T>
          </p>
        ) : searched?.failed ? (
          <p role="status" className="px-2 py-1 text-muted-foreground">
            <T>Station search is unavailable. Presets still work.</T>
          </p>
        ) : stations.length === 0 ? (
          <p className="px-2 py-1 text-muted-foreground">
            <T>No stations found.</T>
          </p>
        ) : null}
      </div>
      <div className="flex items-center gap-1 border-t border-border/60 pt-2">
        <Button
          variant="outline"
          size="icon-xs"
          aria-label={active ? gt`Pause radio` : gt`Play radio`}
          onClick={player.toggle}
        >
          {active ? <PauseIcon /> : <PlayIcon />}
        </Button>
        <Button
          variant="outline"
          size="icon-xs"
          aria-label={gt`Next station`}
          onClick={player.next}
        >
          <SkipForwardIcon />
        </Button>
        <Button
          variant="outline"
          size="icon-xs"
          aria-label={state.volume ? gt`Mute radio` : gt`Unmute radio`}
          onClick={player.mute}
        >
          {state.volume ? <Volume2Icon /> : <VolumeXIcon />}
        </Button>
        {/* The volume reads as a braille meter; the real slider sits over it for input. */}
        <span data-radio-volume="" className="relative ms-1 inline-flex h-6 w-fit items-center">
          <BrailleMeter value={state.volume} cells={10} className="h-3.5 w-auto" />
          <input
            type="range"
            min={0}
            max={100}
            value={state.volume}
            aria-label={gt`Radio volume`}
            className="absolute inset-0 size-full min-w-0 cursor-pointer opacity-0"
            onChange={(event) => player.setVolume(Number(event.currentTarget.value))}
          />
        </span>
        {homepage ? (
          <Button
            variant="outline"
            size="icon-xs"
            className="ms-auto"
            aria-label={gt`Visit station website`}
            onClick={() => openLink(homepage)}
          >
            <ExternalLinkIcon />
          </Button>
        ) : null}
      </div>
      <small className="text-3xs text-muted-foreground">
        <T>Search powered by Radio Browser.</T>
      </small>
    </div>
  );
}
