// Adapted from NousResearch/hermes-agent desktop radio (MIT). See LICENSE.hermes-agent.
import { APP_VERSION } from "~/branding";

export type Station = {
  readonly id: string;
  readonly name: string;
  readonly description?: string;
  readonly provider?: string;
  readonly url: string;
  readonly homepage?: string | null;
};

/** The parts of a fetch request the radio sets. */
export interface RadioRequest {
  readonly signal: AbortSignal;
  readonly credentials: "omit";
  readonly headers?: Record<string, string>;
}

/** The parts of a fetch response the radio reads. */
export interface RadioResponse {
  readonly ok: boolean;
  readonly status: number;
  json(): Promise<unknown>;
}

/**
 * Network and timers for station search and track metadata. Members are called as methods of
 * the host, so wrap globals (`fetch`, `setTimeout`) rather than passing them bare.
 */
export interface RadioNetwork {
  fetch(url: string, init: RadioRequest): Promise<RadioResponse>;
  setTimeout(run: () => void, ms: number): unknown;
  clearTimeout(handle: unknown): void;
}

/** Persisted radio settings, shared by every window of the app. */
export interface RadioStorage {
  get(key: string, fallback: unknown): unknown;
  set(key: string, value: unknown): void;
}

/** Artist lookups also pace MusicBrainz requests across every window of the app. */
export interface ArtistLookupHost extends RadioNetwork {
  readonly storage: RadioStorage;
  /** Runs `task` holding the app-wide lock `name`, waiting for it unless `signal` aborts first. */
  lock<T>(name: string, signal: AbortSignal, task: () => Promise<T>): Promise<T>;
}

const NIGHTRIDE = "https://stream.nightride.fm/";
// oxlint-disable noli/no-untranslated-copy -- broadcasters' own taglines, shown as given like the directory's tags
export const PRESETS: readonly Station[] = [
  {
    id: "chillsynth",
    name: "Chillsynth",
    description: "Soft focus · warm synths",
    provider: "Nightride FM",
    url: `${NIGHTRIDE}chillsynth.mp3`,
    homepage: "https://nightride.fm/?station=chillsynth",
  },
  {
    id: "nightride",
    name: "Nightride",
    description: "Synthwave · after hours",
    provider: "Nightride FM",
    url: `${NIGHTRIDE}nightride.mp3`,
    homepage: "https://nightride.fm/",
  },
  {
    id: "darksynth",
    name: "Darksynth",
    description: "Dark electronics · high energy",
    provider: "Nightride FM",
    url: `${NIGHTRIDE}darksynth.mp3`,
    homepage: "https://nightride.fm/?station=darksynth",
  },
  {
    id: "spacesynth",
    name: "Spacesynth",
    description: "Cosmic synths · retro futures",
    provider: "Nightride FM",
    url: `${NIGHTRIDE}spacesynth.mp3`,
    homepage: "https://nightride.fm/?station=spacesynth",
  },
  {
    id: "paradise-main",
    name: "Main Mix",
    description: "Eclectic · human selected",
    provider: "Radio Paradise",
    url: "https://stream.radioparadise.com/aac-128",
    homepage: "https://radioparadise.com/",
  },
  {
    id: "paradise-mellow",
    name: "Mellow Mix",
    description: "A gentler pace",
    provider: "Radio Paradise",
    url: "https://stream.radioparadise.com/mellow-flac",
    homepage: "https://radioparadise.com/",
  },
  {
    id: "weqx",
    name: "102.7 WEQX",
    description: "The Real Alternative · Manchester, VT",
    provider: "WEQX",
    url: "https://stream.surfernetwork.com/cc6a319f460vv",
    homepage: "https://www.weqx.com/",
  },
  {
    id: "kexp",
    name: "90.3 KEXP",
    description: "Where the music matters · Seattle, WA",
    provider: "KEXP",
    url: "https://kexp.streamguys1.com/kexp160.aac",
    homepage: "https://www.kexp.org/",
  },
  {
    id: "fluxfm-chillhop",
    name: "ChillHop",
    description: "Lo-fi hip hop · relaxed study beats",
    provider: "FluxFM",
    url: "https://fluxfm.streamabc.net/flx-chillhop-mp3-320-1595440",
    homepage: "https://www.fluxfm.de/channels/e3d6cb48-55bb-41c5-ab72-9def83aa3ca8",
  },
  {
    id: "eve-radio",
    name: "EVE Radio",
    description: "GamingNow · EVE community radio",
    provider: "GamingNow",
    url: "https://media01.gamingnow.net:8010/erweb.mp3",
    homepage: "https://gamingnow.net/eve-radio/",
  },
];
// oxlint-enable noli/no-untranslated-copy

export function httpsUrl(value: unknown): string | null {
  if (typeof value !== "string") return null;
  try {
    const url = new URL(value);
    return url.protocol === "https:" && !url.username && !url.password ? url.href : null;
  } catch {
    return null;
  }
}

/** Whether a persisted value is a playable station: string id and name, and a credential-free HTTPS URL. */
export function validStation(value: unknown): value is Station {
  if (typeof value !== "object" || value === null) return false;
  const station: { id?: unknown; name?: unknown; url?: unknown } = value;
  return (
    typeof station.id === "string" && typeof station.name === "string" && !!httpsUrl(station.url)
  );
}

/** Runs `run` with a signal that aborts with `signal` or after `ms`. */
async function withTimeout<T>(
  signal: AbortSignal,
  ms: number,
  network: RadioNetwork,
  run: (signal: AbortSignal) => Promise<T>,
): Promise<T> {
  const controller = new AbortController();
  const abort = () => controller.abort(signal.reason);
  if (signal.aborted) abort();
  else signal.addEventListener("abort", abort, { once: true });
  const timer = network.setTimeout(
    () =>
      controller.abort(
        Object.assign(new Error(`Timed out after ${ms} ms`), { name: "TimeoutError" }),
      ),
    ms,
  );
  try {
    return await run(controller.signal);
  } finally {
    network.clearTimeout(timer);
    signal.removeEventListener("abort", abort);
  }
}

/** GETs JSON without credentials; rejects on a non-2xx status, when `signal` aborts or after ten seconds. */
export function fetchJson(url: string, signal: AbortSignal, network: RadioNetwork) {
  return withTimeout(signal, 10_000, network, async (combined) => {
    const response = await network.fetch(url, { signal: combined, credentials: "omit" });
    if (!response.ok) throw new Error(`HTTP ${response.status}`);
    return response.json();
  });
}

type DirectoryServer = { readonly name?: unknown };
type DirectoryStation = {
  readonly stationuuid?: string;
  readonly name?: string;
  readonly url_resolved?: unknown;
  readonly homepage?: unknown;
  readonly hls?: unknown;
  readonly tags?: string;
};

let directoryServers = ["https://de1.api.radio-browser.info"];
let discovered = false;

/**
 * Searches the Radio Browser directory by name: HTTPS, non-HLS streams only, one result per
 * stream URL. The mirror list is discovered once per page.
 */
export async function searchStations(
  text: string,
  signal: AbortSignal,
  network: RadioNetwork,
): Promise<Station[]> {
  if (!discovered) {
    try {
      const servers = (await fetchJson(
        `${directoryServers[0]}/json/servers`,
        signal,
        network,
      )) as DirectoryServer[];
      const hosts = [
        ...new Set(
          servers
            .map((server) => server.name)
            .filter(
              (name): name is string =>
                typeof name === "string" && /^[a-z0-9-]+\.api\.radio-browser\.info$/.test(name),
            ),
        ),
      ];
      if (hosts.length) {
        directoryServers = hosts.map((name) => `https://${name}`).sort(() => Math.random() - 0.5);
      }
      discovered = true;
    } catch (error) {
      if (signal.aborted) throw error;
    }
  }
  const params = new URLSearchParams({
    name: text,
    limit: "60",
    hidebroken: "true",
    order: "votes",
    reverse: "true",
  });
  for (const server of directoryServers.slice(0, 3)) {
    try {
      const rows = (await fetchJson(
        `${server}/json/stations/search?${params}`,
        signal,
        network,
      )) as DirectoryStation[];
      const seen = new Set<string>();
      return rows.flatMap((row) => {
        const url = httpsUrl(row.url_resolved);
        if (!url || !row.stationuuid || !row.name || row.hls || seen.has(url)) return [];
        seen.add(url);
        return [
          {
            id: row.stationuuid,
            name: row.name.trim(),
            url,
            provider: "Radio Browser",
            description: row.tags?.split(",").slice(0, 2).join(" · ") || "",
            homepage: httpsUrl(row.homepage),
          },
        ];
      });
    } catch (error) {
      if (signal.aborted) throw error;
    }
  }
  throw new Error("Directory unavailable");
}

export function sameStation(a: Station, b: Station): boolean {
  return a.id === b.id || a.url === b.url;
}

/** Drops later stations that repeat an earlier id or URL. */
export function uniqueStations(items: readonly Station[]): Station[] {
  const ids = new Set<string>();
  const urls = new Set<string>();
  return items.filter((item) => {
    if (ids.has(item.id) || urls.has(item.url)) return false;
    ids.add(item.id);
    urls.add(item.url);
    return true;
  });
}

const BRAILLE_DOTS = [
  [1, 2, 4, 64],
  [8, 16, 32, 128],
] as const;

/**
 * Draws samples in [-1, 1] as a connected trace of braille cells, two samples per cell column
 * and `rows` cells (four dots each) high.
 */
export function brailleTrace(samples: readonly number[], rows = 2): string[] {
  const width = samples.length / 2;
  const cells = Array.from<number>({ length: width * rows }).fill(0);
  const center = (rows * 4 - 1) / 2;
  const row = (value: number) =>
    Math.max(0, Math.min(rows * 4 - 1, Math.round(center - value * center)));
  let previous = row(samples[0] ?? 0);
  samples.forEach((value, x) => {
    const y = row(value);
    for (let point = Math.min(previous, y); point <= Math.max(previous, y); point++) {
      const cell = Math.floor(point / 4) * width + Math.floor(x / 2);
      cells[cell] = (cells[cell] ?? 0) | BRAILLE_DOTS[x % 2 === 0 ? 0 : 1][point % 4]!;
    }
    previous = y;
  });
  return cells.map((cell) => String.fromCharCode(0x2800 | cell));
}

type IcecastSource = {
  readonly title?: unknown;
  readonly artist?: unknown;
  readonly metadata?: { readonly artist?: unknown };
};

/** Artist and title of an Icecast status source, splitting "Artist - Title" when no artist is given. */
export function trackCredit(source: unknown): { artist: string; title: string } {
  const item = typeof source === "object" && source !== null ? (source as IcecastSource) : null;
  const raw = typeof item?.title === "string" ? item.title.trim() : "";
  const explicit = item?.artist || item?.metadata?.artist;
  const parts = raw.match(/^(.+?)\s[-–—]\s(.+)$/);
  const prefix = parts?.[1]?.trim() ?? "";
  const artist = typeof explicit === "string" ? explicit.trim() : prefix;
  // Only separate an explicit artist prefix when it actually matches.
  const title = parts && prefix === artist ? (parts[2] ?? "").trim() : raw;
  return { artist: raw ? artist : "", title };
}

const MUSICBRAINZ_USER_AGENT = `NoliRadio/${APP_VERSION} (https://github.com/MelonSmasher/noli)`;

function artistRequest(path: string, signal: AbortSignal, host: ArtistLookupHost) {
  // The lock and persisted timestamp pace lookups across windows.
  return host.lock("noli:radio:artist-lookup", signal, async () => {
    const last = host.storage.get("local.artistRequestAt", 0);
    const delay = Math.max(0, 1100 - (Date.now() - (typeof last === "number" ? last : 0)));
    if (delay) {
      const paced = Promise.withResolvers<void>();
      host.setTimeout(paced.resolve, delay);
      await paced.promise;
    }
    signal.throwIfAborted();
    host.storage.set("local.artistRequestAt", Date.now());
    return withTimeout(signal, 15_000, host, async (combined) => {
      const response = await host.fetch(`https://musicbrainz.org/ws/2/${path}`, {
        signal: combined,
        credentials: "omit",
        headers: { "User-Agent": MUSICBRAINZ_USER_AGENT },
      });
      if (!response.ok) throw new Error(`Artist lookup: HTTP ${response.status}`);
      return response.json();
    });
  });
}

type ArtistRelation = {
  readonly ended?: boolean;
  readonly type?: string;
  readonly url?: { readonly resource?: unknown };
};

function artistProfile(relations: readonly ArtistRelation[] | undefined): string | null {
  const links = (relations ?? [])
    .filter((item) => !item.ended)
    .flatMap((item) => {
      const href = httpsUrl(item.url?.resource);
      if (!href) return [];
      const url = new URL(href);
      if (
        url.hostname === "open.spotify.com" &&
        /^\/artist\/[a-zA-Z0-9]{22}\/?$/.test(url.pathname)
      )
        return [{ href, rank: 0 }];
      if (
        item.type === "bandcamp" &&
        /^[^.]+\.bandcamp\.com$/.test(url.hostname) &&
        url.pathname === "/"
      )
        return [{ href, rank: 1 }];
      if (
        item.type === "official homepage" &&
        !["open.spotify.com", "bandcamp.com"].includes(url.hostname)
      )
        return [{ href, rank: 2 }];
      return [];
    });
  return links.toSorted((a, b) => a.rank - b.rank)[0]?.href ?? null;
}

function normalizedArtist(name: string): string {
  return name.normalize("NFKC").trim().toLowerCase();
}

type AppleArtist = {
  readonly wrapperType?: string;
  readonly artistName: string;
  readonly artistLinkUrl?: unknown;
};

/**
 * A profile URL for exactly the named artist: Apple Music when one artist matches, else a
 * Spotify, Bandcamp or official link from MusicBrainz. Null when the name is ambiguous or unknown.
 */
export async function resolveArtist(
  artist: string,
  signal: AbortSignal,
  host: ArtistLookupHost,
): Promise<string | null> {
  // Apple's public artist search gives direct profile URLs without API keys; never use song results.
  const params = new URLSearchParams({ term: artist, entity: "musicArtist", limit: "10" });
  try {
    const result = (await fetchJson(`https://itunes.apple.com/search?${params}`, signal, host)) as {
      results?: AppleArtist[];
    };
    const matches = (result.results ?? []).filter(
      (item) =>
        item.wrapperType === "artist" &&
        normalizedArtist(item.artistName) === normalizedArtist(artist),
    );
    if (matches.length > 1) return null;
    const href = matches.length === 1 ? httpsUrl(matches[0]?.artistLinkUrl) : null;
    if (href) {
      const url = new URL(href);
      if (
        url.hostname === "music.apple.com" &&
        /^\/[a-z]{2}\/artist\/[^/]+\/\d+$/.test(url.pathname)
      ) {
        url.search = "";
        return url.href;
      }
    }
  } catch (error) {
    if (signal.aborted) throw error;
  }
  return resolveMusicBrainzArtist(artist, signal, host);
}

type MusicBrainzArtist = { readonly id: string; readonly name: string; readonly score: number };

async function resolveMusicBrainzArtist(
  artist: string,
  signal: AbortSignal,
  host: ArtistLookupHost,
): Promise<string | null> {
  const escaped = artist.replace(/[+\-!(){}[\]^"~*?:\\/&|]/g, "\\$&");
  const params = new URLSearchParams({ query: `artist:"${escaped}"`, fmt: "json", limit: "5" });
  const result = (await artistRequest(`artist/?${params}`, signal, host)) as {
    artists?: MusicBrainzArtist[];
  };
  const artists = result.artists ?? [];
  const matches = artists.filter(
    (item) => normalizedArtist(item.name) === normalizedArtist(artist),
  );
  const match = matches[0];
  // Never turn the top fuzzy match or an ambiguous artist name into a credit.
  if (matches.length !== 1 || !match || match.score !== 100 || artists.length === 5) return null;
  if (!/^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/.test(match.id)) return null;
  const profile = (await artistRequest(
    `artist/${match.id}?inc=url-rels&fmt=json`,
    signal,
    host,
  )) as {
    relations?: ArtistRelation[];
  };
  return artistProfile(profile.relations);
}
