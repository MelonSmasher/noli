<script lang="ts">
  import { tick, untrack, type Snippet } from "svelte";
  import { clientCall, forgeLoginConfiguration, forgeLoginBegin, forgeLoginObserve, forgeLoginCancel } from "$lib/api";
  import { settingsScope as scope } from "$lib/settings-scope.svelte";
  import { store } from "$lib/store.svelte";
  import Icon from "../Icon.svelte";
  import ForgeRegistrationSettings from "./ForgeRegistrationSettings.svelte";
  import SettingsSection from "./SettingsSection.svelte";
  import SettingsNotice from "./SettingsNotice.svelte";
  import SettingsRow from "./SettingsRow.svelte";
  import StatusChip from "./StatusChip.svelte";
  import Skeleton from "../loading/Skeleton.svelte";
  import SettingsLoading from "./SettingsLoading.svelte";
  import { deploymentBase, deploymentHost, deploymentOrigin, githubAppName, readProjectConnections } from "$lib/forge-connections";
  import { forgeSetup } from "$lib/forge-setup.svelte";
  import type { ForgeAccountsRequest, ForgeConnection, ForgeCredentialScope, ForgeKind, ForgeLoginConfiguration, ForgeLoginView, ForgeLoginFailureReason, ForgeProjectConnection, NativeForgeAccount } from "@melonsmasher/noli-contracts";

  // The rest of the Forge page renders between Accounts and the Danger section, which stays last.
  let { children }: { children?: Snippet } = $props();
  let actionMachine = $state("");
  const machineId = $derived(actionMachine && scope.connectedIds.includes(actionMachine) ? actionMachine : scope.machineId);
  const connected = $derived(store.isConnected(machineId));
  const ownerStamp = $derived(JSON.stringify([scope.target, machineId, connected,
    store.servers[machineId]?.generation, store.servers[machineId]?.info?.server_id]));
  let connections = $state<ForgeConnection[]>([]);
  const publishedConnections = $derived(store.servers[machineId]?.info?.forges ?? []);
  const forgeStamp = $derived(JSON.stringify(publishedConnections));
  let observedConnections = $state<ForgeConnection[]>([]);
  const currentConnections = $derived(reconcileConnections(connections, observedConnections));
  let busy = $state(false);
  let error = $state("");
  let refreshError = $state("");
  let dialog = $state<HTMLDialogElement | null>(null);
  let dialogOpen = $state(false);
  let step = $state<"service" | "host" | "signin" | "success" | "artifact">("service");
  let providerUnknown = $state(false);
  let detailsAccount = $state<string | null>(null);
  let confirmAccount = $state<string | null>(null);
  let successAccount = $state<NativeForgeAccount | null>(null);
  let successConnections = $state<ForgeProjectConnection[] | null>(null);
  let suggestions = $state<{ host: string; address: string; provider: ForgeKind | null }[]>([]);
  let suggestionGeneration = 0;
  let provider = $state<ForgeKind>("github");
  let webBase = $state("https://github.com");
  let restBase = $state("https://api.github.com");
  let graphqlBase = $state("https://api.github.com/graphql");
  let caPem = $state("");
  let artifactRegistryBase = $state("");
  let artifactConnection = $state<ForgeConnection | null>(null);
  let copied = $state("");
  let tokenOrigin = $state("");
  let reconnectAccount = $state("");
  let token = $state("");
  let credentialScope = $state<ForgeCredentialScope>("fleet");
  let generation = 0;
  let reloadSequence = 0;
  let actionSequence = 0;
  let mounted = true;
  let tokenMode = $state(false);
  let configuration = $state<ForgeLoginConfiguration | null>(null);
  let configurationLoading = $state(false);
  let configurationError = $state("");
  let configurationSequence = 0;
  let registrationSaving = $state(false);
  let editingRegistration = $state(false);
  let editorVersion = $state(0);
  let loginVersion = 0;
  let loginView = $state<ForgeLoginView | null>(null);
  let loginPending = $state(false);
  let loginMessage = $state("");
  let loginError = $state("");
  let nativeBarrier = Promise.resolve();
  type Owner = { machineId: string; generation: number; connectionGeneration: number | undefined; serverId: string | undefined };
  type LoginOwner = Owner & { version: number; origin: string; originRevision: number; reconnect: string; scope: ForgeCredentialScope; authorizationGeneration: number | undefined };
  type LoginOperation = { owner: LoginOwner; id: string; sequence: number };
  let operation: LoginOperation | null = null;
  let pendingSelection: { owner: LoginOwner; account: string } | null = null;
  let loginAuthority: LoginOwner | null = null;
  const selectedConnection = $derived(currentConnections.find(connection => connection.origin.id === tokenOrigin));
  const selectedAccount = $derived(selectedConnection?.accounts.find(account => account.id === reconnectAccount));
  const providerName = $derived(selectedConnection?.origin.provider === "gitlab" ? "GitLab" : "GitHub");
  const loginIdentity = $derived(JSON.stringify([editorVersion, tokenOrigin, reconnectAccount, credentialScope,
    selectedConnection?.origin.revision, selectedAccount?.authorization_generation, selectedAccount?.scope, selectedAccount?.state]));
  const accountCards = $derived.by(() => {
    const cards = new Map<string, { machine: string; connection: ForgeConnection; account: NativeForgeAccount }>();
    for (const id of scope.connectedIds) {
      for (const connection of id === machineId ? currentConnections : store.servers[id]?.info?.forges ?? []) {
        for (const account of connection.accounts) {
          const previous = cards.get(account.id);
          if (!previous || account.authorization_generation > previous.account.authorization_generation
            || account.authorization_generation === previous.account.authorization_generation && account.state === "ready") cards.set(account.id, { machine: id, connection, account });
        }
      }
    }
    return [...cards.values()];
  });
  const loginFailures: Record<ForgeLoginFailureReason, string> = {
    unauthorized_controller: "Sign in from the main Noli window.",
    disconnected: "The machine disconnected. Reconnect it and check accounts before signing in again.",
    cancelled: "Sign-in was cancelled. Check accounts before signing in again.",
    expired: "Sign-in expired. Start a new sign-in when ready.",
    origin_or_account_changed: "The origin or account changed. Review it before signing in again.",
    not_found: "Sign-in is no longer available. Check accounts before signing in again.",
    capacity: "Too many sign-ins are in progress. Finish or cancel one first.",
    invalid_configuration: "Sign-in configuration changed or is invalid. Review the app registration.",
    invalid_callback: "The sign-in callback was rejected. Start a new sign-in when ready.",
    callback_busy: "The registered sign-in port is in use. Close the other sign-in or application using it.",
    callback_resource_exhausted: "Too many open files to sign in. Close some apps and try again.",
    callback_unavailable: "Couldn't start the sign-in listener. Check local network permissions.",
    denied: "Sign-in was declined. No new approval was granted.",
    unsupported: "Native sign-in is unavailable for this origin. Use a scoped token.",
    provider: "Sign-in could not be completed. Check accounts before trying again.",
    account: "The approved account could not be connected. Check accounts before trying again.",
    unknown_outcome: "Account installation could not be confirmed. Check refreshed accounts before starting a new sign-in.",
  };

  // A private read can lead the stream, but must never roll back observed authority.
  function reconcileConnections(snapshot: ForgeConnection[], previous: ForgeConnection[]): ForgeConnection[] {
    const result = snapshot.flatMap(connection => {
      const published = publishedConnections.find(value => value.origin.id === connection.origin.id);
      const before = previous.find(value => value.origin.id === connection.origin.id);
      if (!published) return before ? [] : [connection];
      const accounts = connection.accounts.flatMap(account => {
        const current = published.accounts.find(value => value.id === account.id);
        if (!current) return before?.accounts.some(value => value.id === account.id) ? [] : [account];
        return [current.authorization_generation >= account.authorization_generation ? current : account];
      });
      for (const account of published.accounts) {
        if (!accounts.some(value => value.id === account.id)) accounts.push(account);
      }
      return [{ ...(published.origin.revision >= connection.origin.revision ? published : connection), accounts }];
    });
    for (const connection of publishedConnections) {
      if (!result.some(value => value.origin.id === connection.origin.id)) result.push(connection);
    }
    return result;
  }
  function owner(): Owner {
    return { machineId, generation, connectionGeneration: store.servers[machineId]?.generation, serverId: store.servers[machineId]?.info?.server_id };
  }
  function owns(value: Owner): boolean {
    return mounted && connected && value.machineId === machineId && value.generation === generation
      && value.connectionGeneration === store.servers[value.machineId]?.generation
      && value.serverId === store.servers[value.machineId]?.info?.server_id;
  }
  function loginOwner(): LoginOwner | null {
    if (!connected || !selectedConnection || (reconnectAccount && (!selectedAccount || selectedAccount.state === "revoked" || selectedAccount.scope !== credentialScope))) return null;
    return { ...owner(), version: loginVersion, origin: tokenOrigin, originRevision: selectedConnection.origin.revision,
      reconnect: reconnectAccount, scope: credentialScope, authorizationGeneration: selectedAccount?.authorization_generation };
  }
  function ownsSelection(value: LoginOwner, allowInstallation = false): boolean {
    if (!owns(value)) return false;
    const account = selectedAccount;
    const installed = allowInstallation && loginAuthority === value && (loginPending || pendingSelection?.owner === value)
      && account?.state === "ready" && value.authorizationGeneration !== undefined
      && account.authorization_generation === value.authorizationGeneration + 1;
    return value.origin === tokenOrigin
      && value.originRevision === selectedConnection?.origin.revision && value.reconnect === reconnectAccount
      && value.scope === credentialScope && (value.authorizationGeneration === account?.authorization_generation || installed)
      && (!value.reconnect || (account?.state !== "revoked" && account?.scope === value.scope));
  }
  function ownsLogin(value: LoginOwner): boolean {
    return value.version === loginVersion && ownsSelection(value, true);
  }
  async function refreshAccounts(value: Owner): Promise<"applied" | "failed" | "obsolete"> {
    if (!owns(value)) return "obsolete";
    const sequence = ++reloadSequence;
    const stamp = forgeStamp;
    const current = () => owns(value) && sequence === reloadSequence && stamp === forgeStamp;
    try {
      const response = await invoke(value.machineId, { op: "connections" });
      if (!current()) return "obsolete";
      if (response.op !== "connections") { refreshError = "Could not load forge accounts."; return "failed"; }
      const reconciled = reconcileConnections(response.result, publishedConnections);
      // Reject a snapshot behind metadata already received on this connection.
      if (reconciled.some(connection => {
        const received = response.result.find(value => value.origin.id === connection.origin.id);
        return !received || received.origin.revision !== connection.origin.revision
          || connection.accounts.some(account => {
            const receivedAccount = received.accounts.find(value => value.id === account.id);
            return !receivedAccount || receivedAccount.authorization_generation !== account.authorization_generation
              || receivedAccount.scope !== account.scope || receivedAccount.state !== account.state;
          });
      })) return "obsolete";
      connections = reconciled;
      refreshError = "";
      const selection = pendingSelection;
      if (selection && ownsLogin(selection.owner) && currentConnections.some(connection => connection.origin.id === selection.owner.origin
        && connection.origin.revision === selection.owner.originRevision
        && connection.accounts.some(account => account.id === selection.account && account.state === "ready" && account.scope === selection.owner.scope
          && (!selection.owner.reconnect || account.authorization_generation === (selection.owner.authorizationGeneration ?? 0) + 1)))) {
        const account = currentConnections.find(connection => connection.origin.id === selection.owner.origin)?.accounts.find(account => account.id === selection.account);
        if (account) void showSuccess(account, selection.owner);
      }
      return "applied";
    } catch {
      if (!current()) return "obsolete";
      refreshError = "Could not load forge accounts.";
      return "failed";
    }
  }
  async function cancelOperation(value: LoginOperation): ReturnType<typeof refreshAccounts> {
    try { await forgeLoginCancel(value.owner.machineId, value.id); }
    catch { /* A lost cancellation response says nothing about installation. */ }
    return refreshAccounts(value.owner);
  }
  function invalidateLogin(): void {
    loginVersion++;
    const previous = operation;
    operation = null; pendingSelection = null; loginAuthority = null;
    loginView = null; loginPending = false; loginMessage = ""; loginError = "";
    if (previous) nativeBarrier = nativeBarrier.then(async () => { await cancelOperation(previous); });
  }
  function closeLogin(): void {
    invalidateLogin(); configurationSequence++; editorVersion++;
    configuration = null; configurationLoading = false; configurationError = "";
    tokenOrigin = ""; reconnectAccount = ""; token = ""; tokenMode = false; registrationSaving = false; editingRegistration = false;
  }
  function openLogin(connection: ForgeConnection, accountId = ""): void {
    closeLogin(); caPem = "";
    dialogOpen = true; step = "signin"; successAccount = null; successConnections = null;
    tokenOrigin = connection.origin.id; reconnectAccount = accountId;
    credentialScope = connection.accounts.find(account => account.id === accountId)?.scope ?? (scope.fleet ? "fleet" : "this_machine");
    error = "";
  }
  function changeLoginMethod(useToken: boolean): void {
    const pending = loginPending;
    invalidateLogin(); token = ""; tokenMode = useToken;
    if (!useToken) void loadConfiguration();
    if (pending) loginMessage = "Cancellation requested. A credential may already have been installed. Check accounts before continuing.";
  }
  async function loadConfiguration(): Promise<void> {
    const value = loginOwner();
    const sequence = ++configurationSequence;
    configuration = null; configurationError = "";
    if (!value) { configurationLoading = false; return; }
    configurationLoading = true;
    try {
      const result = await forgeLoginConfiguration(value.machineId, value.origin);
      if (ownsSelection(value) && sequence === configurationSequence) {
        if (result.origin !== value.origin || result.provider !== selectedConnection?.origin.provider) configurationError = "The origin changed. Reload sign-in configuration.";
        else configuration = result;
      }
    } catch {
      if (ownsSelection(value) && sequence === configurationSequence) configurationError = "Could not load sign-in configuration. Check the machine connection.";
    } finally {
      if (sequence === configurationSequence) configurationLoading = false;
    }
  }
  async function unknownOutcome(value: LoginOwner, cancel?: LoginOperation): Promise<void> {
    if (ownsLogin(value)) {
      operation = null; pendingSelection = null; loginAuthority = null;
      loginPending = false; loginView = null; loginMessage = "";
      loginError = loginFailures.unknown_outcome;
    }
    if (cancel) await cancelOperation(cancel);
    else await refreshAccounts(value);
  }
  async function acceptView(value: LoginOperation, view: ForgeLoginView): Promise<boolean> {
    const terminal = view.state.state === "succeeded" || view.state.state === "failed";
    if (view.id !== value.id || view.origin !== value.owner.origin || view.scope !== value.owner.scope
      || !Number.isSafeInteger(view.sequence) || view.sequence < 0 || view.sequence < value.sequence || (!terminal && view.sequence === value.sequence)
      || (view.state.state === "succeeded" && value.owner.reconnect !== "" && view.state.account !== value.owner.reconnect)) {
      await unknownOutcome(value.owner, value);
      return false;
    }
    if (!ownsLogin(value.owner) || operation !== value) return false;
    value.sequence = view.sequence;
    loginView = ownsSelection(value.owner) ? view : { ...view, device: null };
    if (!terminal) return true;
    if (view.state.state === "succeeded") pendingSelection = { owner: value.owner, account: view.state.account };
    operation = null; loginPending = false;
    // Terminal views do not retain the device code in the controlling UI.
    loginView = { ...view, device: null };
    if (view.state.state === "succeeded") {
      loginMessage = "Sign-in succeeded. Refresh accounts to select the account.";
      await refreshAccounts(value.owner);
    } else if (view.state.state === "failed") {
      loginAuthority = null;
      loginMessage = "";
      loginError = loginFailures[view.state.reason];
      if (view.state.reason === "invalid_configuration") void loadConfiguration();
      await refreshAccounts(value.owner);
    }
    return false;
  }
  async function observeLogin(value: LoginOperation): Promise<void> {
    try {
      while (ownsLogin(value.owner) && operation === value) {
        const view = await forgeLoginObserve(value.owner.machineId, value.id, value.sequence);
        if (!ownsLogin(value.owner) || operation !== value) {
          if (view.state.state === "succeeded" || view.state.state === "failed") await refreshAccounts(value.owner);
          return;
        }
        if (!await acceptView(value, view)) return;
      }
    } catch {
      if (ownsLogin(value.owner) && operation === value) await unknownOutcome(value.owner, value);
    }
  }
  function beginLogin(): void {
    if (busy || loginPending || tokenMode || configurationLoading || !configuration?.registration) return;
    invalidateLogin();
    const value = loginOwner();
    const revision = configuration.revision;
    if (!value) return;
    loginPending = true; token = "";
    // Serialize native ownership changes, including a begin that returns after its editor closed.
    nativeBarrier = nativeBarrier.then(async () => {
      if (!ownsLogin(value)) return;
      loginAuthority = value;
      try {
        const view = await forgeLoginBegin(value.machineId, { origin: value.origin, scope: value.scope, reconnect: value.reconnect || null }, revision);
        const next = { owner: value, id: view.id, sequence: -1 };
        if (!ownsLogin(value)) { await cancelOperation(next); return; }
        operation = next;
        if (await acceptView(next, view)) void observeLogin(next);
      } catch { await unknownOutcome(value); }
    });
  }

  $effect(() => {
    void loginIdentity;
    untrack(() => {
      // Publication precedes the terminal receipt. A single ready-generation advance
      // may be our reconnect; hide the code and await that operation's verdict only.
      if (loginAuthority && ownsLogin(loginAuthority) && !ownsSelection(loginAuthority)) {
        token = "";
        if (loginPending) loginMessage = "The account changed. Loading this sign-in's outcome.";
        if (loginView) loginView = { ...loginView, device: null };
        return;
      }
      invalidateLogin(); token = "";
      if (tokenOrigin && (!selectedConnection || (reconnectAccount && (!selectedAccount || selectedAccount.state === "revoked")))) {
        closeDialog(); error = "The host or account changed. Select an account to continue.";
        return;
      }
      if (reconnectAccount && selectedAccount && selectedAccount.state !== "revoked") credentialScope = selectedAccount.scope;
      if (tokenOrigin) void loadConfiguration();
    });
  });
  $effect(() => {
    void store.preferences[machineId]?.revision;
    untrack(() => { if (tokenOrigin && !registrationSaving) void loadConfiguration(); });
  });

  async function invoke(id: string, request: ForgeAccountsRequest) {
    return (await clientCall(id, { command: "forge", request })).result;
  }
  async function reload() {
    return refreshAccounts(owner());
  }
  $effect(() => {
    void ownerStamp;
    untrack(() => {
      mounted = true; generation++; actionSequence++; busy = false;
      closeLogin();
      dialogOpen = false; caPem = "";
      chooseProvider("github"); credentialScope = scope.fleet ? "fleet" : "this_machine";
      connections = []; observedConnections = []; error = ""; refreshError = "";
    });
    return () => { mounted = false; generation++; closeLogin(); };
  });
  $effect(() => {
    void forgeStamp;
    void machineId;
    void store.servers[machineId]?.generation;
    void store.servers[machineId]?.info?.server_id;
    const available = connected;
    untrack(() => {
      connections = currentConnections;
      observedConnections = publishedConnections;
      if (available) void reload();
    });
  });
  async function act(work: (send: (request: ForgeAccountsRequest) => ReturnType<typeof invoke>) => Promise<void>, editorCurrent?: () => boolean) {
    if (busy || !connected) return;
    const value = owner();
    const id = value.machineId;
    const current = ++actionSequence;
    const stale = () => !owns(value) || current !== actionSequence;
    invalidateLogin();
    busy = true; error = "";
    try {
      await nativeBarrier;
      if (stale() || editorCurrent && !editorCurrent()) return;
      await work(async (request) => {
        if (stale()) throw new Error("The selected machine changed.");
        const result = await invoke(id, request);
        if (stale()) throw new Error("The selected machine changed.");
        return result;
      });
      if (!stale()) await reload();
    } catch (cause) {
      if (!stale() && (!editorCurrent || editorCurrent())) error = cause instanceof Error ? cause.message : "Forge request failed.";
    } finally { if (current === actionSequence) busy = false; }
  }
  function chooseProvider(value: ForgeKind) {
    provider = value;
    webBase = value === "github" ? "https://github.com" : "https://gitlab.com";
    restBase = value === "github" ? "https://api.github.com" : "https://gitlab.com/api/v4";
    graphqlBase = value === "github" ? "https://api.github.com/graphql" : "https://gitlab.com/api/graphql";
  }
  async function connectToken() {
    const selection = loginOwner();
    if (busy || !connected || !tokenMode || !token || !selection) return;
    const value = token; token = "";
    const origin = tokenOrigin;
    const account = reconnectAccount;
    const sharing = credentialScope;
    const version = editorVersion;
    const current = () => owns(selection) && dialogOpen && version === editorVersion && origin === tokenOrigin && account === reconnectAccount;
    await act(async (send) => {
      if (!current() || !ownsSelection(selection)) throw new Error("The account changed. Please try again.");
      const result = await send(account ? { op: "reconnect_token", account, token: value } : { op: "connect_token", origin, token: value, scope: sharing });
      if (current() && (result.op === "connect_token" || result.op === "reconnect_token")) await showSuccess(result.result, selection);
    }, current);
  }
  function verificationAge(verified: number) {
    if (verified <= 0) return "Not observed";
    const minutes = Math.max(0, Math.floor((Date.now() - verified) / 60_000));
    return `${minutes < 60 ? `${minutes} minutes` : minutes < 1440 ? `${Math.floor(minutes / 60)} hours` : `${Math.floor(minutes / 1440)} days`} before this view, ${new Date(verified).toLocaleString()}`;
  }
  /** Opens a provider page this account published: its App's install page or an installation's settings. */
  async function openAccountLink(card: { machine: string; connection: ForgeConnection; account: NativeForgeAccount }, url: string) {
    const target = scope.target; const server = store.servers[card.machine];
    const publication = server?.info?.forges; const epoch = server?.generation;
    const current = () => target === scope.target && store.isConnected(card.machine) && store.servers[card.machine] === server
      && server?.generation === epoch && server?.info?.forges === publication && accountCards.some(value => value.machine === card.machine
        && value.connection.origin.id === card.connection.origin.id && value.connection.origin.revision === card.connection.origin.revision
        && value.account.id === card.account.id && value.account.state === "ready"
        && value.account.authorization_generation === card.account.authorization_generation
        && (value.account.app_install_url === url || value.account.installation_access?.some(installation => installation.configure_url === url)));
    if (!current()) return;
    error = "";
    try { await store.openLink(url); }
    catch (cause) { if (current()) error = cause instanceof Error ? cause.message : "Couldn't open GitHub."; }
  }
  function closeDialog() {
    closeLogin(); dialogOpen = false; error = ""; copied = "";
  }
  async function editArtifactRegistry(card: { machine: string; connection: ForgeConnection }) {
    const target = scope.target; const server = store.servers[card.machine]; const epoch = server?.generation;
    actionMachine = card.machine;
    await tick();
    if (!connected || machineId !== card.machine || scope.target !== target || server !== store.servers[card.machine] || epoch !== server?.generation || card.connection.origin.provider !== "gitlab") return;
    closeLogin(); error = ""; artifactConnection = card.connection;
    artifactRegistryBase = card.connection.origin.artifact_registry_base ?? "";
    step = "artifact"; dialogOpen = true;
  }
  async function saveArtifactRegistry() {
    if (busy || !connected || !artifactConnection) return;
    const text = artifactRegistryBase.trim();
    const registry = text ? deploymentBase(text) : null;
    if (text && (!text.startsWith("https://") || !registry)) { error = "Enter a credential-free HTTPS npm endpoint, or leave it empty to disable handoff."; return; }
    const previous = artifactConnection; const value = owner();
    const current = () => owns(value) && dialogOpen && step === "artifact" && artifactConnection === previous;
    if (!currentConnections.some(connection => connection.origin.id === previous.origin.id && connection.origin.revision === previous.origin.revision)) { error = "This host changed. Reopen Artifact Registry settings before saving."; return; }
    busy = true; error = "";
    try {
      const origin = { ...previous.origin, artifact_registry_base: registry, revision: previous.origin.revision + 1 };
      const result = await invoke(value.machineId, { op: "configure_origin", origin, ca_pem: null });
      if (!current()) return;
      if (result.op !== "configure_origin") throw new Error("Couldn't save Artifact Registry settings.");
      if ((result.result.origin.artifact_registry_base ?? null) !== registry) throw new Error("This machine does not support Artifact Registry configuration.");
      connections = [...currentConnections.filter(connection => connection.origin.id !== origin.id), result.result];
      closeDialog();
    } catch (cause) { if (current()) error = cause instanceof Error ? cause.message : "Couldn't save Artifact Registry settings."; }
    finally { if (owns(value)) busy = false; }
  }
  async function start(host: string | null = null, kind: ForgeKind | null = null) {
    const target = scope.target;
    actionMachine = scope.machineId;
    await tick();
    if (!connected || target !== scope.target) return;
    closeLogin(); error = ""; copied = ""; caPem = "";
    dialogOpen = true; step = "service"; successAccount = null; successConnections = null;
    if (host) await chooseService(kind, host);
  }
  async function chooseService(kind: ForgeKind | null, host: string, custom = false) {
    providerUnknown = !kind; chooseProvider(kind ?? "gitlab"); webBase = host;
    const base = deploymentBase(host);
    const existing = currentConnections.find(value => deploymentBase(value.origin.web_base) === base);
    if (existing && !custom) {
      provider = existing.origin.provider;
      if (scope.connectedIds.every(id => store.servers[id]?.info?.forges.some(value => deploymentBase(value.origin.web_base) === base))) openLogin(existing);
      else { restBase = existing.origin.rest_base; graphqlBase = existing.origin.graphql_base ?? ""; await configureHost(); }
      return;
    }
    step = "host"; restBase = ""; graphqlBase = "";
    if (!custom && kind && (base === "https://github.com" || base === "https://gitlab.com")) await configureHost();
  }
  async function configureHost() {
    if (busy || !connected) return;
    const base = deploymentBase(webBase);
    if (!base) { error = "Enter an address such as git.example.com or https://example.com/gitlab."; return; }
    const value = owner(); const target = scope.target; const ids = [...scope.connectedIds];
    const version = editorVersion;
    const current = () => owns(value) && target === scope.target && dialogOpen && version === editorVersion;
    busy = true; error = "";
    try {
      let selected: ForgeConnection | null = null;
      for (const id of ids) {
        if (!current()) return;
        const server = store.servers[id]; const epoch = server?.generation;
        const previous = (id === machineId ? currentConnections : server?.info?.forges ?? []).find(connection => deploymentBase(connection.origin.web_base) === base);
        if (previous) { if (id === machineId) selected = previous; continue; }
        const origin = deploymentOrigin(provider, base);
        if (restBase.trim()) origin.rest_base = restBase.trim().replace(/\/+$/, "");
        if (graphqlBase.trim()) origin.graphql_base = graphqlBase.trim().replace(/\/+$/, "");
        const result = await invoke(id, { op: "configure_origin", origin, ca_pem: caPem.trim() || null });
        if (!current() || server !== store.servers[id] || epoch !== server?.generation || !store.isConnected(id)) return;
        if (result.op !== "configure_origin") throw new Error("Couldn't connect this host. Please try again.");
        if (id === machineId) selected = result.result;
      }
      if (!selected) throw new Error("Connect a machine before adding an account.");
      connections = [...currentConnections.filter(connection => connection.origin.id !== selected.origin.id), selected];
      openLogin(selected);
    } catch (cause) { if (current()) error = cause instanceof Error ? cause.message : "Couldn't connect this host."; }
    finally { if (owns(value)) busy = false; }
  }
  async function showSuccess(account: NativeForgeAccount, value: Owner) {
    if (!owns(value)) return;
    closeLogin(); step = "success"; successAccount = account; dialogOpen = true; successConnections = null;
    const version = editorVersion;
    try {
      const result = await readProjectConnections(value.machineId, true);
      if (owns(value) && version === editorVersion && step === "success") successConnections = result;
    } catch (cause) { if (owns(value) && version === editorVersion) error = cause instanceof Error ? cause.message : "Couldn't refresh projects. Retry from Repositories."; }
  }
  async function accountAction(card: { machine: string; connection: ForgeConnection; account: NativeForgeAccount }, action: "reconnect" | "share" | "disconnect") {
    const target = scope.target; actionMachine = card.machine;
    await tick();
    if (target !== scope.target || !connected) return;
    const connection = currentConnections.find(value => value.origin.id === card.connection.origin.id);
    const account = connection?.accounts.find(value => value.id === card.account.id);
    if (!connection || !account || account.authorization_generation !== card.account.authorization_generation) return;
    if (action === "reconnect") { openLogin(connection, account.id); return; }
    await act(async send => {
      await send(action === "share" ? { op: "set_scope", account: account.id, scope: "fleet" } : { op: "logout", account: account.id });
      confirmAccount = null;
    });
  }
  function editSignInApp() {
    invalidateLogin(); editingRegistration = true;
  }
  async function appEdited() {
    const version = editorVersion; const origin = tokenOrigin;
    await loadConfiguration();
    if (version === editorVersion && origin === tokenOrigin) editingRegistration = false;
  }
  async function appSaved() { await loadConfiguration(); beginLogin(); }
  async function copy(value: string) {
    try { await navigator.clipboard.writeText(value); copied = value; }
    catch { error = "Couldn't copy. Select the code and copy it manually."; }
  }
  const tokenUrl = $derived(selectedConnection ? selectedConnection.origin.web_base + (selectedConnection.origin.provider === "gitlab" ? "/-/user_settings/personal_access_tokens?name=Noli&scopes=api" : "/settings/tokens/new?description=Noli&scopes=repo%2Cread%3Aorg%2Cproject") : "");
  $effect(() => { if (dialogOpen && dialog && !dialog.open) dialog.showModal(); });
  $effect(() => {
    if (forgeSetup.request && connected) {
      const request = forgeSetup.take();
      if (request) untrack(() => void start(request.host, request.provider));
    }
  });
  const suggestionStamp = $derived(JSON.stringify(scope.connectedIds.map(id => [id, store.servers[id]?.generation, store.servers[id]?.projects, store.servers[id]?.info?.forges])));
  $effect(() => {
    suggestionStamp;
    const epoch = ++suggestionGeneration; const target = scope.target; const ids = [...scope.connectedIds];
    void Promise.all(ids.map(async id => {
      try { return await readProjectConnections(id, false); } catch { return []; }
    })).then(results => {
      if (epoch !== suggestionGeneration || target !== scope.target) return;
      const hosts = new Map<string, { host: string; address: string; provider: ForgeKind | null }>();
      for (const connection of results.flat()) if (connection.host && (connection.status.state === "unknown_host" || connection.status.state === "needs_account")) {
        const origin = ids.flatMap(id => store.servers[id]?.info?.forges ?? []).find(value => value.origin.id === connection.origin)?.origin;
        const address = deploymentBase(origin?.web_base ?? connection.origin ?? connection.host);
        if (address) hosts.set(address, { host: origin?.web_base.replace(/^https?:\/\//, "") ?? connection.host, address, provider: origin?.provider ?? null });
      }
      suggestions = [...hosts.values()];
    });
    return () => { suggestionGeneration++; };
  });
</script>

<SettingsSection id="forge-accounts" title="Accounts" description="Connect once. Your projects find their repositories automatically.">
  {#snippet headerAction()}{#if accountCards.length}<button class="btn primary sm" disabled={!connected || busy} onclick={() => start()}><Icon name="plus" size={14} />Add account</button>{/if}{/snippet}
  {#if !connected}<SettingsNotice>Connect a selected machine to add an account.</SettingsNotice>{/if}
  {#if error && !dialogOpen}<SettingsNotice tone="bad">{error}</SettingsNotice>{/if}{#if refreshError}<SettingsNotice tone="bad">{refreshError}</SettingsNotice>{/if}
  {#if !accountCards.length}
    <div class="empty"><div class="service-marks"><Icon name="github" size={24} /><Icon name="gitlab" size={24} /></div><h3>Your code, connected</h3><p>Bring GitHub and GitLab into Noli. No repository mapping required.</p><div class="actions"><button class="btn primary" disabled={!connected || busy} onclick={async () => { await start(); await chooseService("github", "github.com"); }}>Connect GitHub</button><button class="btn" disabled={!connected || busy} onclick={async () => { await start(); await chooseService("gitlab", "gitlab.com"); }}>Connect GitLab</button><button class="btn ghost" disabled={!connected || busy} onclick={() => start()}>Another host…</button></div></div>
  {:else}
    {#each accountCards as card (card.account.id)}
      {@const account = card.account}
      <article class="account-card"><div class="card-top"><Icon name={card.connection.origin.provider === "github" ? "github" : "gitlab"} size={25} /><div class="identity"><strong>{account.login}</strong><span>{deploymentHost(card.connection.origin.web_base)}</span></div><StatusChip tone={account.state === "ready" ? "ok" : account.state === "needs_sign_in" ? "warn" : "muted"} label={account.state === "ready" ? "Connected" : account.state === "needs_sign_in" ? "Sign in again" : "Disconnected"} /><details class="overflow"><summary aria-label={`Actions for ${account.login}`}>•••</summary><div class="menu-surface account-menu"><button class="btn ghost sm" onclick={() => detailsAccount = detailsAccount === account.id ? null : account.id}>Details</button></div></details></div>
      <div class="card-bottom"><small>{account.scope === "fleet" ? "All machines" : `Only on ${store.machineLabel(card.machine)}`}</small>{#if account.state === "needs_sign_in"}<button class="btn sm" disabled={busy} onclick={() => accountAction(card, "reconnect")}>Reconnect</button>{/if}{#if scope.fleet && account.scope === "this_machine" && account.state === "ready"}<button class="btn ghost sm" disabled={busy} onclick={() => accountAction(card, "share")}>Share with all machines</button>{/if}</div>
      {#if card.connection.origin.provider === "gitlab"}<button class="btn ghost sm" disabled={busy} onclick={() => editArtifactRegistry(card)}>Artifact Registry</button>{/if}
      {#if account.method === "github_app" && account.state === "ready" && !account.installations.length}{@const app = account.app_install_url ? githubAppName(account.app_install_url) : "The GitHub App"}<div class="install-note" role="status"><p>{app} isn't installed, so private repositories are hidden. Install it, then reconnect.</p><div class="actions">{#if account.app_install_url}<button class="btn primary sm" onclick={() => openAccountLink(card, account.app_install_url!)}>Install {app} on GitHub</button>{/if}<button class="btn sm" disabled={busy} onclick={() => accountAction(card, "reconnect")}>Reconnect</button></div></div>{/if}
      {#if detailsAccount === account.id}<div class="account-details"><dl><dt>Verified</dt><dd>{verificationAge(account.verified_ms)}</dd><dt>Scopes</dt><dd>{account.scopes.join(", ") || "Not reported"}</dd><dt>Method</dt><dd>{account.method === "scoped_token" ? "Access token" : account.method === "github_app" ? "GitHub App" : "Browser sign-in"}</dd><dt>Installations</dt><dd>{account.installations.join(", ") || "None reported"}</dd></dl>{#each account.installation_access ?? [] as installation (installation.installation_id)}<div class="installation"><strong>{installation.app_slug || `Installation ${installation.installation_id}`}</strong><p>{installation.repository_selection || "Repository access not reported"}</p><p>{Object.entries(installation.permissions).map(([permission, access]) => `${permission}: ${access}`).join(", ")}</p>{#if installation.configure_url && account.state === "ready"}<button class="btn ghost sm" onclick={() => openAccountLink(card, installation.configure_url!)}>Configure installation</button>{/if}</div>{/each}<details><summary>Sign-in app</summary><ForgeRegistrationSettings origin={card.connection.origin} machineId={card.machine} /></details></div>{/if}
      </article>
    {/each}
  {/if}
</SettingsSection>

{@render children?.()}

{#if accountCards.length}
  <SettingsSection id="forge-danger" title="Danger" description="Disconnecting stops Noli from reading or writing through the account. Connect it again to undo.">
    {#each accountCards as card (card.account.id)}
      {@const account = card.account}
      <SettingsRow title={`Disconnect ${account.login}`} description={`${deploymentHost(card.connection.origin.web_base)} · ${account.scope === "fleet" ? "All machines" : `Only on ${store.machineLabel(card.machine)}`}`} tone="danger" labelled={false}>
        {#snippet control()}<button class="btn danger sm" type="button" disabled={busy || account.state === "revoked"} aria-expanded={confirmAccount === account.id} onclick={() => confirmAccount = confirmAccount === account.id ? null : account.id}>Disconnect…</button>{/snippet}
        {#if confirmAccount === account.id}<div class="account-details" role="group" aria-label={`Confirm disconnecting ${account.login}`}><p>Disconnect {account.login}? {account.scope === "fleet" ? "This disconnects the shared account across your machines." : "Noli will stop using this account on this machine."}</p><div class="actions"><button class="btn danger sm" disabled={busy} onclick={() => accountAction(card, "disconnect")}>Disconnect</button><button class="btn ghost sm" onclick={() => confirmAccount = null}>Keep connected</button></div></div>{/if}
      </SettingsRow>
    {/each}
  </SettingsSection>
{/if}

{#if dialogOpen}
<dialog bind:this={dialog} class="connect-dialog" aria-labelledby="connect-forge-title" oncancel={event => { event.preventDefault(); closeDialog(); }}>
  <button class="btn ghost sm close" aria-label="Close" onclick={closeDialog}><Icon name="x" size={18} /></button>
  {#if step === "service"}
    <h2 id="connect-forge-title">Connect an account</h2><p class="lede">Where does your code live?</p>
    {#if suggestions.length}<h3 class="eyebrow">Suggested from your projects</h3><div class="suggestions">{#each suggestions as suggestion (suggestion.address)}<button class="service" onclick={() => chooseService(suggestion.provider, suggestion.address)}><Icon name="server" size={22} /><span><strong>{suggestion.host}</strong><small>Connect your projects</small></span><Icon name="chevron" size={13} /></button>{/each}</div>{/if}
    <div class="services"><button class="service" onclick={() => chooseService("github", "github.com")}><Icon name="github" size={28} /><span><strong>GitHub</strong><small>github.com</small></span></button><button class="service" onclick={() => chooseService("gitlab", "gitlab.com")}><Icon name="gitlab" size={28} /><span><strong>GitLab</strong><small>gitlab.com</small></span></button><button class="service" onclick={() => chooseService("github", "", true)}><Icon name="server" size={25} /><span><strong>GitHub Enterprise</strong><small>Your organization's host</small></span></button><button class="service" onclick={() => chooseService("gitlab", "", true)}><Icon name="server" size={25} /><span><strong>Self-managed GitLab</strong><small>Your organization's host</small></span></button></div>
  {:else if step === "host"}
    <h2 id="connect-forge-title">Connect your host</h2>
    <p class="lede">Enter git.example.com or a deployment address such as https://example.com/gitlab.</p>
    <form onsubmit={event => { event.preventDefault(); void configureHost(); }}>
      <label>Address<input class="input" bind:value={webBase} required placeholder="git.example.com or https://example.com/gitlab" autocomplete="url" disabled={busy} /></label>
      {#if providerUnknown}<fieldset class="provider-choice"><legend>Service</legend><label><input type="radio" bind:group={provider} value="github" />GitHub Enterprise</label><label><input type="radio" bind:group={provider} value="gitlab" />GitLab</label></fieldset>{/if}
      <details><summary>Advanced</summary><div class="advanced-fields"><label>REST API URL<input class="input" type="url" bind:value={restBase} placeholder="Default for this address" disabled={busy} /></label><label>GraphQL API URL<input class="input" type="url" bind:value={graphqlBase} placeholder="Default for this address" disabled={busy} /></label><label>Custom CA certificate (PEM)<textarea class="input" bind:value={caPem} rows="4" autocomplete="off" spellcheck="false" disabled={busy}></textarea></label></div></details>
      <button class="btn primary wide" disabled={busy}>{busy ? "Connecting host…" : "Continue"}</button>
      <button class="btn ghost" type="button" disabled={busy} onclick={() => step = "service"}>Back</button>
    </form>
  {:else if step === "artifact"}
    <h2 id="connect-forge-title">Artifact Registry</h2>
    <p class="lede">Your GitLab Artifact Registry npm endpoint. Requires GitLab EE 19.1 with token exchange.</p>
    <form onsubmit={event => { event.preventDefault(); void saveArtifactRegistry(); }}>
      <label>npm registry URL<input class="input" type="url" bind:value={artifactRegistryBase} placeholder="https://ar.example.com/npm" autocomplete="url" disabled={busy} /></label>
      <p class="muted">Saved on {store.machineLabel(machineId)}. Leave empty to turn off.</p>
      <button class="btn primary wide" disabled={busy}>{busy ? "Saving…" : "Save changes"}</button>
    </form>
  {:else if step === "signin"}
    <div class="signin-mark">{#if loginPending}<span class="loading-delay" aria-hidden="true"><Skeleton width="34px" height="34px" /></span>{:else}<Icon name={selectedConnection?.origin.provider === "gitlab" ? "gitlab" : "github"} size={34} />{/if}</div><h2 id="connect-forge-title">{loginPending ? "Continue in your browser" : `Connect ${providerName}`}</h2><p class="lede">{selectedConnection ? deploymentHost(selectedConnection.origin.web_base) : ""}</p><p class="scope-note">{credentialScope === "fleet" ? "Shared with all your machines" : `Only on ${store.machineLabel(machineId)}`}</p>
    {#if loginPending}<div class="progress" aria-live="polite"><p>{loginMessage || "Waiting for approval in your browser…"}</p>{#if loginView?.state.state === "awaiting_approval" && loginView.device}{@const device = loginView.device}<small>Enter this code</small><button class="device-code" data-tooltip="Copy code" aria-label={`Copy sign-in code ${device.user_code}`} onclick={() => copy(device.user_code)}>{device.user_code}</button><button class="btn ghost" onclick={() => store.openLink(device.verification_uri)}>{device.verification_uri}</button>{#if copied === device.user_code}<small role="status">Code copied</small>{/if}{/if}<button class="btn ghost" onclick={() => { invalidateLogin(); loginMessage = "Cancellation requested. Accounts are being refreshed."; }}>Cancel sign-in</button></div>
    {:else if tokenMode}<form onsubmit={event => { event.preventDefault(); void connectToken(); }}><label>Access token<input class="input" type="password" bind:value={token} required autocomplete="new-password" spellcheck="false" disabled={busy} /></label><button class="btn ghost sm" type="button" onclick={() => store.openLink(tokenUrl)}>Create a token on {providerName}</button><p class="muted">{providerName === "GitLab" ? "Use the api scope." : "Use repo, read:org and project scopes."}</p><button class="btn primary wide" disabled={busy || !token}>{busy ? "Connecting…" : "Connect account"}</button><button class="btn ghost" type="button" disabled={busy} onclick={() => changeLoginMethod(false)}>Use browser sign-in</button></form>
    {:else}
      {#if configurationLoading}<SettingsLoading label="Loading sign-in configuration…" />
      {:else if configurationError}<p class="error" role="alert">{configurationError}</p><button class="btn" onclick={loadConfiguration}>Try again</button>
      {:else if configuration?.registration && selectedConnection}
        {#if editingRegistration}
          <h3>Sign-in app</h3>
          <p class="muted">Correct the Client ID or callback registered for this address.</p>
          <ForgeRegistrationSettings origin={selectedConnection.origin} {machineId} onbusy={value => registrationSaving = value} onsaved={appEdited} />
          <button class="btn ghost wide" disabled={registrationSaving} onclick={() => editingRegistration = false}>Back to sign-in</button>
        {:else}
          <button class="btn primary wide" disabled={busy} onclick={beginLogin}>Sign in with {providerName}</button>
          <button class="btn ghost wide" disabled={busy} onclick={editSignInApp}>Edit sign-in app</button>
        {/if}
      {:else if selectedConnection}<ForgeRegistrationSettings origin={selectedConnection.origin} {machineId} setup onbusy={value => registrationSaving = value} onsaved={appSaved} />{/if}
      <button class="btn ghost wide token-alternative" disabled={busy || registrationSaving} onclick={() => changeLoginMethod(true)}>Use an access token instead</button>
    {/if}
    {#if loginError}<p class="error" role="alert">{loginError}</p>{/if}{#if loginMessage && !loginPending}<p class="muted" role="status">{loginMessage}</p>{/if}
  {:else}
    {@const uninstalled = successAccount?.method === "github_app" && !successAccount.installations.length}
    {@const installUrl = successAccount?.app_install_url ?? null}
    {@const app = installUrl ? githubAppName(installUrl) : "The GitHub App"}
    <div class="success-mark"><Icon name="check" size={34} /></div><h2 id="connect-forge-title">Connected as {successAccount?.login}</h2>{#if uninstalled}<div class="install-note" role="status"><p>{app} isn't installed, so private repositories are hidden. Install it, then reconnect.</p>{#if installUrl}<button class="btn primary" onclick={() => void store.openLink(installUrl)}>Install {app} on GitHub</button>{/if}</div>{:else}<p class="lede">Your account is ready.</p>{/if}{#if successConnections}<p>{successConnections.filter(value => value.status.state === "connected").length} projects connected</p>{@const attention = successConnections.filter(value => value.status.state !== "connected" && value.status.state !== "no_remote")}{#if attention.length}<p class="muted">{attention.length} {attention.length === 1 ? "project needs" : "projects need"} attention. See Repositories below.</p>{/if}{:else}<p class="muted" role="status"><span class="spinner sm"></span>Connecting your projects…</p>{/if}<button class="btn primary wide" onclick={closeDialog}>Done</button>
  {/if}
  {#if error}<p class="error" role="alert">{error}</p>{/if}
</dialog>
{/if}

<style>
  h2 { font-size: var(--fs-lg); letter-spacing: -.025em; margin: 0; }
  h3 { margin: 0; font-size: var(--fs-md); }
  p { font-size: var(--fs-sm); line-height: 1.6; overflow-wrap: anywhere; }
  .empty p, .muted, small, .lede { color: var(--muted); }
  .actions { display: flex; gap: 8px; flex-wrap: wrap; }
  .empty { padding: 24px 16px; text-align: center; }
  .empty .service-marks, .empty .actions { justify-content: center; }
  .empty h3 { font-weight: 500; }
  .empty p { margin: 4px auto 14px; max-width: 420px; font-size: var(--fs-xs); }
  .service-marks { display: flex; gap: 14px; margin-bottom: 12px; color: var(--muted); }
  .account-card { padding: 12px 16px; min-width: 0; }
  .card-top, .card-bottom { display: flex; align-items: center; gap: 12px; }
  .card-bottom { margin-top: 14px; padding-left: 37px; flex-wrap: wrap; }
  .card-bottom small { flex: 1; font-size: var(--fs-xs); }
  .identity { min-width: 0; flex: 1; }
  .identity strong, .identity span { display: block; overflow-wrap: anywhere; }
  .identity span { color: var(--muted); font-size: var(--fs-xs); margin-top: 4px; }
  .overflow { position: relative; }
  .overflow summary { list-style: none; padding: 8px; }
  .overflow summary::-webkit-details-marker { display: none; }
  .account-menu { position: absolute; z-index: 5; right: 0; top: 100%; min-width: 150px; display: grid; padding: 6px; }
  .account-menu button { justify-content: flex-start; }
  .account-details { border-top: 1px solid var(--border); margin-top: 16px; padding-top: 14px; }
  dl { display: grid; grid-template-columns: auto minmax(0, 1fr); gap: 8px 16px; font-size: var(--fs-xs); }
  dt { color: var(--muted); }
  dd { margin: 0; overflow-wrap: anywhere; }
  .install-note { border: 1px solid var(--warn); background: var(--warn-soft); border-radius: var(--radius); padding: 12px 14px; margin: 14px 0; }
  .install-note p { margin: 0 0 10px; }
  .installation { padding: 12px 0; font-size: var(--fs-sm); }
  .installation p { margin: 5px 0; color: var(--muted); }
  summary { cursor: pointer; font-size: var(--fs-sm); padding: 8px 0; }
  .connect-dialog { position: fixed; margin: auto; width: min(520px, calc(100vw - 28px)); max-height: calc(100dvh - 40px); overflow-y: auto; background: var(--panel); color: var(--text); border: 1px solid var(--border); border-radius: var(--radius-lg); padding: 32px; box-sizing: border-box; box-shadow: var(--shadow); }
  .connect-dialog::backdrop { background: color-mix(in srgb, var(--bg) 65%, transparent); backdrop-filter: blur(6px); }
  .connect-dialog h2 { padding-right: 20px; }
  .close { position: absolute; right: 12px; top: 12px; }
  .lede { margin: 8px 0 24px; }
  .services { display: grid; grid-template-columns: 1fr 1fr; gap: 10px; }
  .service { font: inherit; color: var(--text); background: var(--panel-raised); border: 1px solid var(--border); border-radius: var(--radius); padding: 18px 14px; display: flex; align-items: center; gap: 12px; text-align: left; cursor: pointer; min-width: 0; }
  .service:hover { border-color: var(--accent); }
  .service span { min-width: 0; flex: 1; }
  .service strong { display: block; font-size: var(--fs-sm); overflow-wrap: anywhere; }
  .service small { display: block; margin-top: 4px; font-size: var(--fs-xs); }
  .suggestions { display: grid; gap: 8px; margin-bottom: 22px; }
  .eyebrow { font-size: var(--fs-xs); color: var(--muted); margin-bottom: 10px; }
  form, label, .advanced-fields { display: grid; gap: 8px; min-width: 0; }
  form, .advanced-fields { gap: 16px; }
  label { font-size: var(--fs-sm); }
  .input { min-width: 0; width: 100%; box-sizing: border-box; }
  .provider-choice { border: 0; padding: 0; display: flex; gap: 16px; flex-wrap: wrap; }
  .provider-choice label { display: flex; align-items: center; }
  .provider-choice input { width: auto; }
  .provider-choice legend { font-size: var(--fs-sm); margin-bottom: 8px; }
  .wide { width: 100%; justify-content: center; min-height: 42px; }
  .signin-mark, .success-mark { display: grid; place-items: center; width: 64px; height: 64px; border-radius: var(--radius-lg); background: var(--panel-raised); margin: 4px 0 20px; }
  .success-mark { color: var(--ok); background: var(--ok-soft); }
  .scope-note { font-size: var(--fs-xs); color: var(--muted); margin: -12px 0 20px; }
  .progress { display: grid; gap: 12px; text-align: center; }
  .device-code { font: inherit; font-family: var(--mono); font-size: 30px; letter-spacing: .12em; font-weight: 600; border: 1px solid var(--border); border-radius: var(--radius); background: var(--panel-raised); color: var(--text); padding: 16px; cursor: pointer; user-select: all; }
  .token-alternative { margin-top: 16px; }
  .error { color: var(--bad); font-size: var(--fs-sm); }
  button:focus-visible, input:focus-visible, summary:focus-visible { outline: 2px solid var(--accent); outline-offset: 3px; }
  @media (max-width: 520px) {
    .connect-dialog { padding: 26px 20px; }
    .services { grid-template-columns: 1fr; }
    .service { padding: 16px; }
    .card-top { flex-wrap: wrap; gap: 8px; }
    .identity { flex-basis: calc(100% - 40px); }
    .card-top > :global(.status-chip) { margin-left: 33px; }
    .overflow { margin-left: auto; }
    .card-bottom { padding-left: 0; }
    .progress .btn { white-space: normal; overflow-wrap: anywhere; }
    .empty { padding: 24px 18px; }
  }
</style>
