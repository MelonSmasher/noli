import { thrownErrorMessage } from "@noli/client-runtime/errors";
import { RefreshIcon } from "~/components/ui/refresh-icon";
import { ExternalLinkIcon, PackagePlusIcon, PaletteIcon, SearchIcon } from "lucide-react";
import { useEffect, useState } from "react";
import {
  createOpenVsxSession,
  installedOpenVsxVersion,
  openVsxErrorMessage,
  type OpenVsxSession,
  type OpenVsxThemeDetails,
  type OpenVsxThemeExtension,
  type OpenVsxThemeSort,
} from "../../openVsxThemes";
import {
  getCustomThemes,
  getStoredCustomThemeCollection,
  replaceCustomThemeCollection,
  type ThemeDefinition,
} from "../../themePalette";
import {
  AlertDialog,
  AlertDialogClose,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogPopup,
  AlertDialogTitle,
} from "../ui/alert-dialog";
import { Alert, AlertDescription } from "../ui/alert";
import { Badge } from "../ui/badge";
import { Button } from "../ui/button";
import { InputGroup, InputGroupAddon, InputGroupInput } from "../ui/input-group";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { Spinner } from "../ui/spinner";
import { getMessages, msg, T, useGT, useMessages, Var, plural, part } from "gt-react";
import { useFormattingLocale } from "../../i18n/I18nProvider";
import type { MessageResolver } from "../../i18n/messages";

const SUGGESTED_SEARCHES = ["Dracula", "Catppuccin", "Nord", "Tokyo Night"];
const SORT_OPTIONS: ReadonlyArray<{ value: OpenVsxThemeSort; label: string }> = [
  { value: "downloadCount", label: msg("Most downloaded") },
  { value: "rating", label: msg("Best rated") },
  { value: "timestamp", label: msg("Newest") },
  { value: "relevance", label: msg("Most relevant") },
];
const SEARCH_DEBOUNCE_MS = 350;

function releaseKey(extension: OpenVsxThemeExtension): string {
  return `${extension.collectionId}@${extension.version}`;
}

/** npm's way of pointing at a license file instead of naming an SPDX license. */
function isCustomLicense(license: string): boolean {
  return /^SEE LICENSE IN\b/i.test(license);
}

export type ThemeInstallContext = Readonly<{
  updated: boolean;
  /** Variants the previous install had and this one does not. */
  removedThemes: ReadonlyArray<ThemeDefinition>;
}>;

type PendingUpdate = Readonly<{
  extension: OpenVsxThemeExtension;
  license: string;
  snapshot: ReadonlyArray<ThemeDefinition>;
  installedVersion: string | null;
}>;

function ThemeExtensionIcon({ url, session }: { url: string | null; session: OpenVsxSession }) {
  const [src, setSrc] = useState<string | null>(null);
  const [failed, setFailed] = useState(false);
  // oxlint-disable-next-line noli/no-unreasoned-state-sync -- fetches the icon through the Open VSX request policy and drops it when the card leaves
  useEffect(() => {
    if (!url) return;
    const controller = new AbortController();
    void session.icon(url, controller.signal).then((objectUrl) => {
      if (!controller.signal.aborted) setSrc(objectUrl);
    });
    return () => controller.abort();
  }, [url, session]);

  return (
    <div className="flex size-10 shrink-0 items-center justify-center overflow-hidden rounded-sm border border-border bg-muted text-muted-foreground">
      {src && !failed ? (
        <img alt="" className="size-full object-cover" src={src} onError={() => setFailed(true)} />
      ) : (
        <PaletteIcon aria-hidden className="size-4" />
      )}
    </div>
  );
}

export interface ThemeSearchView {
  readonly setResults: (results: ReadonlyArray<OpenVsxThemeExtension> | null) => void;
  readonly setError: (error: string | null) => void;
  readonly setIsSearching: (isSearching: boolean) => void;
}

type SearchThemes = OpenVsxSession["search"];

function errorText(cause: unknown, fallback: string, m: MessageResolver): string {
  return (
    openVsxErrorMessage(cause, m) ??
    (cause instanceof Error ? (thrownErrorMessage(cause, m) ?? cause.message) : fallback)
  );
}

/**
 * Owns one dialog session's search traffic: the input debounce, the request in
 * flight, and which key the shown results belong to. Nothing is fetched until
 * the user types or picks a suggestion. Aborting `signal` (the dialog closing)
 * cancels all of it, including an install.
 */
export function createThemeSearch(
  view: ThemeSearchView,
  signal: AbortSignal,
  search: SearchThemes,
) {
  let query = "";
  let sortBy: OpenVsxThemeSort = "downloadCount";
  let debounce: ReturnType<typeof setTimeout> | null = null;
  let request: AbortController | null = null;
  let install: AbortController | null = null;
  // Record successful searches only; rerun after install only for changed query/sort to preserve install
  // errors.
  let shownKey: string | null = null;
  let handledKey: string | null = null;
  let interrupted = false;

  const keyOf = () => `${query}\u0000${sortBy}`;
  const abortRequest = () => {
    request?.abort();
    request = null;
  };
  const cancelDebounce = () => {
    if (debounce !== null) clearTimeout(debounce);
    debounce = null;
  };

  const fetchResults = () => {
    abortRequest();
    const controller = new AbortController();
    request = controller;
    const key = keyOf();
    void search(query, { signal: controller.signal, sortBy })
      .then(
        (results) => {
          if (controller.signal.aborted) return;
          view.setResults(results);
          shownKey = key;
        },
        async (cause: unknown) => {
          const m = await getMessages();
          if (controller.signal.aborted) return;
          view.setResults(null);
          shownKey = null;
          view.setError(errorText(cause, m(msg("Open VSX search failed.")), m));
        },
      )
      .then(() => {
        if (request !== controller) return;
        request = null;
        view.setIsSearching(false);
      });
  };

  const clear = () => {
    cancelDebounce();
    abortRequest();
    shownKey = null;
    handledKey = null;
    view.setResults(null);
    view.setError(null);
    view.setIsSearching(false);
  };

  const settle = () => {
    if (install !== null || signal.aborted || query === "") return;
    const key = keyOf();
    const keyChanged = handledKey !== key;
    if (!keyChanged && !interrupted) return;
    handledKey = key;
    interrupted = false;
    const shouldFetch = shownKey !== key;
    if (shouldFetch || keyChanged) view.setError(null);
    view.setIsSearching(shouldFetch);
    if (shouldFetch) fetchResults();
    else abortRequest();
  };

  signal.addEventListener(
    "abort",
    () => {
      cancelDebounce();
      abortRequest();
      install?.abort();
    },
    { once: true },
  );

  return {
    /** An unsettled query would hit Open VSX for text that is no longer visible, so typing waits. */
    setQuery(nextQuery: string) {
      const trimmed = nextQuery.trim();
      if (trimmed === query) return;
      query = trimmed;
      cancelDebounce();
      // A response for text that is no longer typed must not land while the new text settles.
      if (request !== null) {
        abortRequest();
        handledKey = null;
        view.setIsSearching(false);
      }
      if (trimmed === "") {
        if (install === null) clear();
        return;
      }
      debounce = setTimeout(() => {
        debounce = null;
        settle();
      }, SEARCH_DEBOUNCE_MS);
    },
    setSortBy(nextSort: OpenVsxThemeSort) {
      sortBy = nextSort;
      if (debounce === null) settle();
    },
    /** Enter or re-picking the current suggestion searches again even for the shown key. */
    searchNow() {
      if (install !== null || signal.aborted || query === "") return;
      // A pending debounce for the same key would otherwise restart this search.
      cancelDebounce();
      handledKey = keyOf();
      interrupted = false;
      view.setError(null);
      view.setIsSearching(true);
      fetchResults();
    },
    beginInstall(): AbortSignal {
      abortRequest();
      install?.abort();
      install = new AbortController();
      interrupted = true;
      view.setIsSearching(false);
      return install.signal;
    },
    endInstall(installSignal: AbortSignal): boolean {
      if (install?.signal !== installSignal) return false;
      install = null;
      if (query === "") clear();
      else if (debounce === null) settle();
      return true;
    },
  };
}

export function ThemeSearchSection({
  signal,
  onInstalled,
}: {
  signal: AbortSignal;
  onInstalled: (themes: ReadonlyArray<ThemeDefinition>, context: ThemeInstallContext) => void;
}) {
  const messages = useMessages();
  const gt = useGT();
  const downloadFormat = new Intl.NumberFormat(useFormattingLocale(), {
    notation: "compact",
    maximumFractionDigits: 1,
  });
  const [query, setQuery] = useState("");
  const [sortBy, setSortBy] = useState<OpenVsxThemeSort>("downloadCount");
  const [results, setResults] = useState<ReadonlyArray<OpenVsxThemeExtension> | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [isSearching, setIsSearching] = useState(false);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [details, setDetails] = useState<ReadonlyMap<string, OpenVsxThemeDetails>>(new Map());
  const [pendingUpdate, setPendingUpdate] = useState<PendingUpdate | null>(null);
  const [session] = useState(() => createOpenVsxSession(signal));
  const [themeSearch] = useState(() =>
    createThemeSearch({ setResults, setError, setIsSearching }, signal, session.search),
  );
  const installedThemes = getCustomThemes();

  const changeQuery = (nextQuery: string) => {
    setQuery(nextQuery);
    themeSearch.setQuery(nextQuery);
  };

  const handleSortChange = (value: OpenVsxThemeSort | null) => {
    const nextSort = SORT_OPTIONS.find((option) => option.value === value)?.value;
    if (!nextSort) return;
    setSortBy(nextSort);
    themeSearch.setSortBy(nextSort);
  };

  const unsupportedLicense = (extension: OpenVsxThemeExtension, license: string) =>
    isCustomLicense(license)
      ? gt`“${{ name: extension.displayName }}” uses its own license terms. Only themes under a permissive open-source license (MIT, Apache-2.0, BSD, ISC, MPL-2.0, CC0, 0BSD or Unlicense) can be installed.`
      : license
        ? gt`“${{ name: extension.displayName }}” is licensed under ${{ license }}. Only themes under a permissive open-source license (MIT, Apache-2.0, BSD, ISC, MPL-2.0, CC0, 0BSD or Unlicense) can be installed.`
        : gt`“${{ name: extension.displayName }}” does not declare a license. Only themes under a permissive open-source license (MIT, Apache-2.0, BSD, ISC, MPL-2.0, CC0, 0BSD or Unlicense) can be installed.`;

  /** Downloads and replaces the collection, provided it still matches `snapshot`. */
  const install = async (
    extension: OpenVsxThemeExtension,
    license: string,
    snapshot: ReadonlyArray<ThemeDefinition>,
    installSignal: AbortSignal,
  ) => {
    setBusyId(extension.collectionId);
    setError(null);
    try {
      const themes = await session.install(extension, license, installSignal);
      if (!installSignal.aborted) {
        const imported = replaceCustomThemeCollection(extension.collectionId, themes, {
          expectedCollection: snapshot,
        });
        const kept = new Set(imported.map((theme) => theme.id));
        onInstalled(imported, {
          updated: snapshot.length > 0,
          removedThemes: snapshot.filter((theme) => !kept.has(theme.id)),
        });
      }
    } catch (cause) {
      const m = await getMessages();
      if (!installSignal.aborted) {
        setError(errorText(cause, m(msg("That theme could not be added.")), m));
      }
    }
    if (themeSearch.endInstall(installSignal)) setBusyId(null);
  };

  const handleInstall = async (extension: OpenVsxThemeExtension) => {
    // The license check and a fresh install share one install signal, so no search slips between.
    const installSignal = themeSearch.beginInstall();
    setBusyId(extension.collectionId);
    setError(null);
    let next: PendingUpdate | null = null;
    try {
      const extensionDetails = await session.details(extension);
      if (installSignal.aborted) {
        themeSearch.endInstall(installSignal);
        return;
      }
      setDetails((current) => new Map(current).set(releaseKey(extension), extensionDetails));
      if (!extensionDetails.supported) {
        setError(unsupportedLicense(extension, extensionDetails.license));
      } else {
        // Snapshot now: anything that changes it before the download lands is refused.
        const snapshot = getStoredCustomThemeCollection(extension.collectionId);
        next = {
          extension,
          license: extensionDetails.license,
          snapshot,
          installedVersion: installedOpenVsxVersion(extension, snapshot),
        };
      }
    } catch (cause) {
      const m = await getMessages();
      if (!installSignal.aborted) {
        setError(errorText(cause, m(msg("That theme could not be added.")), m));
      }
    }
    if (next && next.snapshot.length === 0) {
      await install(next.extension, next.license, next.snapshot, installSignal);
      return;
    }
    if (themeSearch.endInstall(installSignal)) setBusyId(null);
    if (next) setPendingUpdate(next);
  };

  const confirmUpdate = () => {
    const pending = pendingUpdate;
    setPendingUpdate(null);
    if (!pending) return;
    let current: ReadonlyArray<ThemeDefinition>;
    try {
      current = getStoredCustomThemeCollection(pending.extension.collectionId);
    } catch (cause) {
      setError(errorText(cause, gt`Installed themes could not be read.`, messages));
      return;
    }
    if (JSON.stringify(current) !== JSON.stringify(pending.snapshot)) {
      setError(gt`Your installed themes changed while this update was open. Review it again.`);
      return;
    }
    void install(pending.extension, pending.license, pending.snapshot, themeSearch.beginInstall());
  };

  return (
    <section className="space-y-3" aria-labelledby="theme-search-heading">
      <div>
        <h3 className="text-sm font-medium" id="theme-search-heading">
          <T>Search community themes</T>
        </h3>
        <p className="mt-0.5 text-muted-foreground text-xs">
          <T>Find open-source themes from Open VSX.</T>
        </p>
      </div>
      <InputGroup size="lg">
        <InputGroupAddon>
          {isSearching ? <Spinner aria-hidden /> : <SearchIcon aria-hidden />}
        </InputGroupAddon>
        {/* Native search inputs clear on Escape even during IME composition. */}
        <InputGroupInput
          aria-label={gt`Search Open VSX themes`}
          autoFocus
          // Editing the query mid-install would clear the install's error before it shows.
          disabled={busyId !== null}
          onChange={(event) => changeQuery(event.currentTarget.value)}
          onKeyDown={(event) => {
            if (event.nativeEvent.isComposing || event.keyCode === 229) return;
            if (event.key === "Escape" && (query || event.repeat)) {
              event.preventDefault();
              event.stopPropagation();
              changeQuery("");
            }
            if (event.key === "Enter" && !isSearching && busyId === null) themeSearch.searchNow();
          }}
          placeholder={gt`Search themes...`}
          role="searchbox"
          type="text"
          value={query}
        />
      </InputGroup>

      {!isSearching || results !== null ? (
        <div className="flex flex-col gap-2 sm:flex-row sm:items-center sm:justify-between">
          <div className="flex min-w-0 flex-wrap items-center gap-1.5">
            <p className="font-chrome text-muted-foreground text-xs">
              <T>Popular</T>
            </p>
            {SUGGESTED_SEARCHES.map((suggestion) => (
              <Button
                key={suggestion}
                disabled={busyId !== null}
                size="xs"
                variant="ghost"
                onClick={() => {
                  if (query.trim() === suggestion) {
                    themeSearch.searchNow();
                  } else {
                    changeQuery(suggestion);
                  }
                }}
              >
                {suggestion}
              </Button>
            ))}
          </div>
          {results && results.length > 0 ? (
            <div className="flex shrink-0 items-center justify-end gap-2">
              <p className="font-chrome text-muted-foreground text-xs">
                <T>Sort</T>
              </p>
              <Select disabled={busyId !== null} value={sortBy} onValueChange={handleSortChange}>
                <SelectTrigger size="sm" className="w-48" aria-label={gt`Sort themes`}>
                  <SelectValue>
                    {messages(SORT_OPTIONS.find((option) => option.value === sortBy)?.label ?? "")}
                  </SelectValue>
                </SelectTrigger>
                <SelectPopup align="end" alignItemWithTrigger={false}>
                  {SORT_OPTIONS.map((option) => (
                    <SelectItem key={option.value} hideIndicator value={option.value}>
                      {messages(option.label)}
                    </SelectItem>
                  ))}
                </SelectPopup>
              </Select>
            </div>
          ) : null}
        </div>
      ) : null}

      <div className="sr-only" role="status">
        {isSearching
          ? gt`Searching themes...`
          : results
            ? gt`${plural(
                { count: results.length },
                {
                  one: part`${{ count: results.length }} theme found.`,
                  other: part`${{ count: results.length }} themes found.`,
                },
              )}`
            : ""}
      </div>

      {error ? (
        <Alert variant="error" role="status" aria-live="polite">
          <AlertDescription>{error}</AlertDescription>
        </Alert>
      ) : null}

      {isSearching && results === null ? (
        <div className="flex min-h-20 items-center justify-center gap-2 text-muted-foreground text-sm">
          <Spinner /> <T>Searching themes...</T>
        </div>
      ) : null}

      {results ? (
        results.length === 0 ? (
          <div className="flex min-h-40 flex-col items-center justify-center rounded-lg border border-dashed text-center">
            <p className="text-sm font-medium">
              <T>No themes found</T>
            </p>
            <p className="mt-1 text-muted-foreground text-xs">
              <T>Try a broader search.</T>
            </p>
          </div>
        ) : (
          <div className="grid gap-2 sm:grid-cols-2">
            {results.map((extension) => {
              const isBusy = busyId === extension.collectionId;
              const isInstalled = installedOpenVsxVersion(extension, installedThemes) !== null;
              const known = details.get(releaseKey(extension));
              const unsupported = known !== undefined && !known.supported;
              const action = isInstalled ? gt`Update` : gt`Install`;
              return (
                <article
                  className="flex min-w-0 flex-col gap-3 rounded-lg border border-border bg-card p-3"
                  data-installed={isInstalled || undefined}
                  data-slot="theme-extension-card"
                  key={extension.collectionId}
                >
                  <div className="flex min-w-0 gap-3">
                    <ThemeExtensionIcon
                      key={extension.iconUrl}
                      session={session}
                      url={extension.iconUrl}
                    />
                    <div className="min-w-0 flex-1">
                      <h4 className="truncate text-sm font-medium">{extension.displayName}</h4>
                      <p className="flex min-w-0 items-baseline gap-2 text-muted-foreground text-xs">
                        <span className="truncate">{extension.namespace}</span>
                        <span className="shrink-0 font-chrome text-2xs tabular-nums">
                          {gt`${plural(
                            { count: extension.downloadCount },
                            {
                              one: part`${{ formatted: downloadFormat.format(extension.downloadCount) }} download`,
                              other: part`${{ formatted: downloadFormat.format(extension.downloadCount) }} downloads`,
                            },
                          )}`}
                        </span>
                      </p>
                    </div>
                  </div>
                  <p className="line-clamp-2 min-h-8 text-muted-foreground text-xs leading-4">
                    {extension.description || gt`A community color theme for your editor.`}
                  </p>
                  <div className="mt-auto flex items-center justify-between gap-2">
                    <div className="flex min-w-0 items-center gap-2">
                      <Button
                        aria-label={gt`View ${{ name: extension.displayName }} on Open VSX`}
                        render={<a href={extension.pageUrl} rel="noreferrer" target="_blank" />}
                        size="icon-micro"
                        variant="ghost-muted"
                      >
                        <ExternalLinkIcon className="size-3.5" />
                      </Button>
                      {known ? (
                        <Badge size="sm" variant={unsupported ? "warning" : "outline"}>
                          {isCustomLicense(known.license)
                            ? gt`Custom license`
                            : known.license || gt`No license`}
                        </Badge>
                      ) : null}
                    </div>
                    <Button
                      aria-label={
                        unsupported
                          ? gt`${{ name: extension.displayName }} can’t be installed`
                          : isInstalled
                            ? isBusy
                              ? gt`Updating ${{ name: extension.displayName }}`
                              : gt`Update ${{ name: extension.displayName }}`
                            : isBusy
                              ? gt`Installing ${{ name: extension.displayName }}`
                              : gt`Install ${{ name: extension.displayName }}`
                      }
                      disabled={busyId !== null || unsupported}
                      size="xs"
                      variant="outline"
                      onClick={() => void handleInstall(extension)}
                    >
                      {isBusy ? <Spinner /> : isInstalled ? <RefreshIcon /> : <PackagePlusIcon />}
                      {isBusy ? (isInstalled ? gt`Updating...` : gt`Installing...`) : action}
                    </Button>
                  </div>
                </article>
              );
            })}
          </div>
        )
      ) : null}

      <AlertDialog
        open={pendingUpdate !== null}
        onOpenChange={(nextOpen) => {
          if (!nextOpen) setPendingUpdate(null);
        }}
      >
        <AlertDialogPopup>
          <AlertDialogHeader>
            <AlertDialogTitle>
              {pendingUpdate?.installedVersion ? (
                <T>
                  Update “<Var>{pendingUpdate.extension.displayName}</Var>”?
                </T>
              ) : (
                <T>
                  Replace “<Var>{pendingUpdate?.extension.displayName}</Var>”?
                </T>
              )}
            </AlertDialogTitle>
            <AlertDialogDescription>
              {pendingUpdate?.installedVersion &&
              pendingUpdate.installedVersion === pendingUpdate.extension.version ? (
                <T>
                  This reinstalls version <Var>{pendingUpdate.extension.version}</Var>. It replaces
                  the installed variants, including any local edits, and brings back variants you
                  removed.
                </T>
              ) : pendingUpdate?.installedVersion ? (
                <T>
                  Version <Var>{pendingUpdate.installedVersion}</Var> is installed; this installs{" "}
                  <Var>{pendingUpdate.extension.version}</Var>. It replaces the installed variants,
                  including any local edits. Variants you removed come back, and variants no longer
                  in the extension are removed.
                </T>
              ) : (
                <T>
                  You already have themes in a collection with this name. Installing from Open VSX
                  replaces them, including any local edits.
                </T>
              )}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogClose render={<Button variant="outline" />}>
              <T>Cancel</T>
            </AlertDialogClose>
            <Button onClick={confirmUpdate}>
              {pendingUpdate?.installedVersion ? <T>Update theme</T> : <T>Replace themes</T>}
            </Button>
          </AlertDialogFooter>
        </AlertDialogPopup>
      </AlertDialog>
    </section>
  );
}
