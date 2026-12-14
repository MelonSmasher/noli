import { afterEach, expect, test, vi } from "vite-plus/test";

import {
  brailleTrace,
  fetchJson,
  PRESETS,
  resolveArtist,
  sameStation,
  searchStations,
  trackCredit,
  uniqueStations,
  validStation,
  type ArtistLookupHost,
  type RadioNetwork,
  type RadioRequest,
  type RadioResponse,
  type Station,
} from "./core";

afterEach(() => {
  vi.restoreAllMocks();
});

const json = (body: unknown, status = 200): RadioResponse => ({
  ok: status >= 200 && status < 300,
  status,
  json: async () => body,
});

/** Never settles until the request's signal aborts, then rejects with its reason. */
const hang = (init: RadioRequest) => {
  const pending = Promise.withResolvers<RadioResponse>();
  init.signal.addEventListener("abort", () => pending.reject(init.signal.reason), { once: true });
  return pending.promise;
};

/** A network whose timers run only when the test fires them; like `fetch`, it rejects at once on an aborted signal. */
function fakeNetwork(
  handle: (url: string, init: RadioRequest) => RadioResponse | Promise<RadioResponse>,
) {
  const requests: { url: string; init: RadioRequest }[] = [];
  const timers = new Map<number, { run: () => void; ms: number }>();
  const waiting = new Map<number, () => void>();
  let nextId = 1;
  const network: RadioNetwork = {
    fetch: async (url, init) => {
      requests.push({ url, init });
      if (init.signal.aborted) throw init.signal.reason;
      return handle(url, init);
    },
    setTimeout: (run, ms) => {
      timers.set(nextId, { run, ms });
      waiting.get(ms)?.();
      waiting.delete(ms);
      return nextId++;
    },
    clearTimeout: (id) => {
      timers.delete(id as number);
    },
  };
  const fire = (ms: number) => {
    for (const [id, timer] of timers) {
      if (timer.ms !== ms) continue;
      timers.delete(id);
      timer.run();
    }
  };
  /** Resolves once a timer of `ms` is pending. */
  const pending = (ms: number) => {
    if ([...timers.values()].some((timer) => timer.ms === ms)) return Promise.resolve();
    const scheduled = Promise.withResolvers<void>();
    waiting.set(ms, scheduled.resolve);
    return scheduled.promise;
  };
  return { network, requests, timers, fire, pending };
}

const station = (id: string, url: string): Station => ({ id, name: id, url });

test("presets are valid, distinct stations", () => {
  expect(PRESETS.length).toBeGreaterThan(0);
  for (const preset of PRESETS) expect(validStation(preset)).toBe(true);
  expect(uniqueStations(PRESETS)).toHaveLength(PRESETS.length);
});

test("only credential-free HTTPS stations with a string id and name are valid", () => {
  expect(validStation(station("a", "https://radio.example/stream"))).toBe(true);
  expect(validStation(station("a", "http://radio.example/stream"))).toBe(false);
  expect(validStation(station("a", "https://user:secret@radio.example/stream"))).toBe(false);
  expect(validStation(station("a", "not a url"))).toBe(false);
  expect(validStation({ id: 1, name: "a", url: "https://radio.example/" })).toBe(false);
  expect(validStation({ id: "a", url: "https://radio.example/" })).toBe(false);
  expect(validStation(null)).toBe(false);
});

test("stations are the same by id or by URL; the first of each duplicate is kept", () => {
  const first = station("a", "https://one.example/");
  expect(sameStation(first, station("a", "https://two.example/"))).toBe(true);
  expect(sameStation(first, station("b", "https://one.example/"))).toBe(true);
  expect(sameStation(first, station("b", "https://two.example/"))).toBe(false);
  const sameId = station("a", "https://three.example/");
  const sameUrl = station("c", "https://one.example/");
  const other = station("d", "https://four.example/");
  expect(uniqueStations([first, sameId, sameUrl, other])).toEqual([first, other]);
});

test("a braille trace has one cell per two samples per row, flat at silence and joined across jumps", () => {
  const flat = brailleTrace(Array.from<number>({ length: 8 }).fill(0));
  expect(flat).toHaveLength(8);
  // Silence rounds onto the top dot row of the bottom cell; the top cells stay blank.
  expect(flat.slice(0, 4)).toEqual(Array.from({ length: 4 }).fill(String.fromCharCode(0x2800)));
  expect(flat.slice(4)).toEqual(
    Array.from({ length: 4 }).fill(String.fromCharCode(0x2800 | 1 | 8)),
  );
  // Rail to rail in one step fills the whole right column between the two points.
  expect(brailleTrace([-1, 1], 1)).toEqual([String.fromCharCode(0x2800 | 64 | 8 | 16 | 32 | 128)]);
  for (const cell of brailleTrace([0.5, -2, 3, 0], 1)) {
    expect(cell.charCodeAt(0) & 0xff00).toBe(0x2800);
  }
});

test("track credits split 'Artist - Title' and prefer an explicit artist", () => {
  expect(trackCredit({ title: " Kavinsky - Nightcall " })).toEqual({
    artist: "Kavinsky",
    title: "Nightcall",
  });
  expect(trackCredit({ title: "Kavinsky – Nightcall", artist: "Kavinsky" })).toEqual({
    artist: "Kavinsky",
    title: "Nightcall",
  });
  // An explicit artist that does not match the prefix leaves the title whole.
  expect(trackCredit({ title: "Live - Set", metadata: { artist: "Someone" } })).toEqual({
    artist: "Someone",
    title: "Live - Set",
  });
  expect(trackCredit({ title: "Untitled" })).toEqual({ artist: "", title: "Untitled" });
  expect(trackCredit({ artist: "Nobody" })).toEqual({ artist: "", title: "" });
  expect(trackCredit(undefined)).toEqual({ artist: "", title: "" });
});

test("fetchJson sends no credentials, rejects non-2xx and clears its timeout", async () => {
  const net = fakeNetwork((url) =>
    url.endsWith("/missing") ? json(null, 404) : json({ ok: true }),
  );
  const signal = new AbortController().signal;
  expect(await fetchJson("https://api.example/data", signal, net.network)).toEqual({ ok: true });
  expect(net.requests[0]?.init.credentials).toBe("omit");
  expect(net.timers.size).toBe(0);
  await expect(fetchJson("https://api.example/missing", signal, net.network)).rejects.toThrow(
    "HTTP 404",
  );
});

test("fetchJson aborts after ten seconds or with its caller", async () => {
  const net = fakeNetwork((_url, init) => hang(init));
  const slow = fetchJson("https://api.example/slow", new AbortController().signal, net.network);
  await Promise.resolve();
  expect([...net.timers.values()].map((timer) => timer.ms)).toEqual([10_000]);
  net.fire(10_000);
  await expect(slow).rejects.toMatchObject({ name: "TimeoutError" });

  const controller = new AbortController();
  const cancelled = fetchJson("https://api.example/slow", controller.signal, net.network);
  await Promise.resolve();
  controller.abort(new Error("closed"));
  await expect(cancelled).rejects.toThrow("closed");
  expect(net.timers.size).toBe(0);

  const already = new AbortController();
  already.abort(new Error("gone"));
  await expect(fetchJson("https://api.example/slow", already.signal, net.network)).rejects.toThrow(
    "gone",
  );
});

// Mirror discovery is page-wide and happens once, so its lifecycle is one scenario.
test("station search discovers mirrors once, filters rows and falls back across servers", async () => {
  let discovery: "fail" | "ok" = "fail";
  const down = new Set<string>();
  const row = (uuid: string, url: unknown, extra: object = {}) => ({
    stationuuid: uuid,
    name: ` ${uuid} `,
    url_resolved: url,
    tags: "synth,retro,night",
    homepage: "http://insecure.example/",
    ...extra,
  });
  const net = fakeNetwork((url) => {
    const { host, pathname } = new URL(url);
    if (pathname === "/json/servers") {
      if (discovery === "fail") throw new Error("offline");
      return json([{ name: "at1.api.radio-browser.info" }, { name: "evil.example.com" }]);
    }
    if (down.has(host)) throw new Error("down");
    return json([
      row("one", "https://one.example/stream", { homepage: "https://one.example/" }),
      row("insecure", "http://two.example/stream"),
      row("hls", "https://three.example/stream.m3u8", { hls: 1 }),
      row("duplicate", "https://one.example/stream"),
      row("", "https://four.example/stream"),
    ]);
  });
  const signal = new AbortController().signal;

  // A failed discovery still searches the default mirror and retries discovery next time.
  expect(await searchStations("synth", signal, net.network)).toEqual([
    {
      id: "one",
      name: "one",
      url: "https://one.example/stream",
      provider: "Radio Browser",
      description: "synth · retro",
      homepage: "https://one.example/",
    },
  ]);
  const search = new URL(net.requests[1]?.url ?? "");
  expect(search.host).toBe("de1.api.radio-browser.info");
  expect(Object.fromEntries(search.searchParams)).toEqual({
    name: "synth",
    limit: "60",
    hidebroken: "true",
    order: "votes",
    reverse: "true",
  });

  discovery = "ok";
  net.requests.length = 0;
  await searchStations("synth", signal, net.network);
  expect(net.requests.map((request) => new URL(request.url).host)).toEqual([
    "de1.api.radio-browser.info",
    "at1.api.radio-browser.info",
  ]);

  // Discovered once: later searches go straight to the vetted mirror.
  net.requests.length = 0;
  down.add("at1.api.radio-browser.info");
  await expect(searchStations("synth", signal, net.network)).rejects.toThrow(
    "Directory unavailable",
  );
  expect(net.requests.map((request) => new URL(request.url).pathname)).toEqual([
    "/json/stations/search",
  ]);

  const controller = new AbortController();
  controller.abort(new Error("typing"));
  await expect(searchStations("synth", controller.signal, net.network)).rejects.toThrow("typing");
});

function artistHost(
  handle: (url: URL, init: RadioRequest) => RadioResponse | Promise<RadioResponse>,
  saved = new Map<string, unknown>(),
) {
  const net = fakeNetwork((url, init) => handle(new URL(url), init));
  const locks: string[] = [];
  const host: ArtistLookupHost = {
    ...net.network,
    storage: {
      get: (key, fallback) => (saved.has(key) ? saved.get(key) : fallback),
      set: (key, value) => {
        saved.set(key, value);
      },
    },
    lock: async (name, _signal, task) => {
      locks.push(name);
      return task();
    },
  };
  return { host, net, locks, saved };
}

const apple = (...artists: { name: string; link: string; type?: string }[]) =>
  json({
    results: artists.map((artist) => ({
      wrapperType: artist.type ?? "artist",
      artistName: artist.name,
      artistLinkUrl: artist.link,
    })),
  });
const MBID = "0383dadf-2a4e-4d10-a46a-e9e041da8eb3";

test("a single Apple Music artist match is returned without its query and without MusicBrainz", async () => {
  const { host, net, locks } = artistHost(() =>
    apple(
      { name: "ＫＡＶＩＮＳＫＹ", link: "https://music.apple.com/us/artist/kavinsky/123?uo=4" },
      {
        name: "Kavinsky",
        link: "https://music.apple.com/us/album/nightcall/9",
        type: "collection",
      },
    ),
  );
  expect(await resolveArtist("Kavinsky", new AbortController().signal, host)).toBe(
    "https://music.apple.com/us/artist/kavinsky/123",
  );
  expect(net.requests.map((request) => new URL(request.url).host)).toEqual(["itunes.apple.com"]);
  expect(locks).toEqual([]);
});

test("an ambiguous Apple artist name resolves to nothing", async () => {
  const { host, net } = artistHost(() =>
    apple(
      { name: "Nova", link: "https://music.apple.com/us/artist/nova/1" },
      { name: "nova", link: "https://music.apple.com/gb/artist/nova/2" },
    ),
  );
  expect(await resolveArtist("Nova", new AbortController().signal, host)).toBeNull();
  expect(net.requests).toHaveLength(1);
});

test("MusicBrainz lookups hold the shared lock, wait out the pacing interval and pick the best profile link", async () => {
  vi.spyOn(Date, "now").mockReturnValue(50_000);
  const { host, net, locks, saved } = artistHost(
    (url, init) => {
      if (url.host === "itunes.apple.com") throw new Error("offline");
      expect(init.headers?.["User-Agent"]).toMatch(
        /^NoliRadio\/\S+ \(https:\/\/github\.com\/MelonSmasher\/noli\)$/,
      );
      if (url.pathname === "/ws/2/artist/") {
        return json({
          artists: [
            { id: MBID, name: "Perturbator", score: 100 },
            { id: "x", name: "Perturbator Tribute", score: 60 },
          ],
        });
      }
      return json({
        relations: [
          { type: "official homepage", url: { resource: "https://perturbator.example/" } },
          { type: "bandcamp", url: { resource: "https://perturbator.bandcamp.com/" } },
          {
            type: "streaming",
            ended: true,
            url: { resource: "https://open.spotify.com/artist/0123456789abcdefghijkl" },
          },
        ],
      });
    },
    new Map([["local.artistRequestAt", 49_500]]),
  );
  const pending = resolveArtist("Perturbator", new AbortController().signal, host);
  // 500 ms since the last request in any window: 600 of the 1100 ms interval remain.
  await net.pending(600);
  expect([...net.timers.values()].map((timer) => timer.ms)).toEqual([600]);
  net.fire(600);
  // The profile request follows the search immediately, so it waits the whole interval.
  await net.pending(1100);
  expect([...net.timers.values()].map((timer) => timer.ms)).toEqual([1100]);
  net.fire(1100);
  expect(await pending).toBe("https://perturbator.bandcamp.com/");
  expect(locks).toEqual(["noli:radio:artist-lookup", "noli:radio:artist-lookup"]);
  expect(saved.get("local.artistRequestAt")).toBe(50_000);
  expect(new URL(net.requests[1]?.url ?? "").searchParams.get("query")).toBe(
    'artist:"Perturbator"',
  );
});

test("fuzzy, ambiguous or malformed MusicBrainz matches never become a credit", async () => {
  vi.spyOn(Date, "now").mockReturnValue(50_000);
  const cases = [
    { score: 90, id: MBID, total: 1 },
    { score: 100, id: MBID, total: 5 },
    { score: 100, id: "not-an-mbid", total: 1 },
  ];
  for (const { score, id, total } of cases) {
    const others = Array.from({ length: total - 1 }, (_, index) => ({
      id: MBID,
      name: `Other ${index}`,
      score: 50,
    }));
    const { host, net } = artistHost((url) =>
      url.host === "itunes.apple.com"
        ? apple()
        : json({ artists: [{ id, name: "Gost", score }, ...others] }),
    );
    expect(await resolveArtist("Gost", new AbortController().signal, host)).toBeNull();
    expect(net.requests.filter((request) => request.url.includes("musicbrainz"))).toHaveLength(1);
  }
});

test("aborting during the Apple lookup rejects instead of falling back", async () => {
  const controller = new AbortController();
  const { host, net } = artistHost((_url, init) => hang(init));
  const pending = resolveArtist("Kavinsky", controller.signal, host);
  await Promise.resolve();
  controller.abort(new Error("station changed"));
  await expect(pending).rejects.toThrow("station changed");
  expect(net.requests).toHaveLength(1);
});
