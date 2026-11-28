import { onDestroy, untrack } from "svelte";
import { clientCall } from "./api";
import { requiresSettingTrust, supportsSetting } from "./native-settings";
import { store } from "./store.svelte";
import type { NativeControlRequest, NativeControlResponse, NativeSettingsSnapshot, NativeSettingChange, NativeSettingScope } from "@melonsmasher/noli-contracts";

// Routing and Advanced can change a default while the composer stays mounted.
// Share the last native observation; loads still refresh at surface/host changes.
const snapshots = $state<Record<string, Record<string, NativeSettingsSnapshot | undefined>>>({});

export class NativeSettingsController {
  get snapshot(): NativeSettingsSnapshot | null {
    return snapshots[this.machineId]?.[this.profile] ?? null;
  }
  set snapshot(snapshot: NativeSettingsSnapshot | null) {
    if (snapshot) {
      const machineId = this.machineId;
      snapshots[machineId] ??= {};
      snapshots[machineId][this.profile] = snapshot;
    } else {
      const profiles = snapshots[this.machineId];
      if (profiles) delete profiles[this.profile];
    }
  }
  loading = $state(false);
  saving = $state(false);
  error = $state("");
  machineId = $state("");
  profile = $state("default");
  #generation = 0;
  #following: { key: string; stop: () => void } | null = null;

  /**
   * The server acknowledges Apply and Sync Resolve once the change is durable
   * and applies it to the native runtime afterwards. The preferences stream
   * reports that per setting (`sync.pending_keys`, `sync.application_errors`
   * keyed `"<profile>:<key>"`); servers without `pending_keys` still report
   * the profile leaving `pending_profiles`. Subscribe, then read once (a
   * completion before the subscription is not missed), then reload whenever
   * this setting's status changes, until it is no longer pending. No polling.
   */
  #followApplication(key: string): void {
    const machineId = this.machineId, profile = this.profile;
    this.#following?.stop();
    const release = store.watchPreferences(machineId);
    let stopEffect = () => {};
    const following = { key, stop: () => {
      stopEffect();
      release();
      if (this.#following === following) this.#following = null;
    } };
    this.#following = following;
    const check = () => {
      if (this.#following !== following) return;
      if (this.machineId !== machineId || this.profile !== profile) { following.stop(); return; }
      void this.load(machineId, profile).then(() => {
        if (this.#following !== following) return;
        const setting = this.snapshot?.settings.find(value => value.key === key);
        if (setting?.error || setting?.status === "drift" || setting?.status === "incompatible") {
          this.error = setting.error || "The preference was retained but has not been applied by the native runtime. Reload to review its status.";
        }
        if (setting?.status !== "pending") following.stop();
      });
    };
    const scoped = `${profile}:${key}`;
    const status = () => {
      const sync = store.preferences[machineId]?.sync as { pending_profiles?: string[]; pending_keys?: string[]; application_errors?: Record<string, string> } | undefined;
      return JSON.stringify([sync?.pending_keys?.includes(scoped) ?? null, (sync?.pending_profiles ?? []).includes(profile), sync?.application_errors?.[scoped] ?? sync?.application_errors?.[profile] ?? null]);
    };
    // The baseline is the state at subscription, not at the effect's first flush:
    // an item delivered in between is a change, not the starting point.
    let last = untrack(status);
    stopEffect = $effect.root(() => {
      $effect(() => {
        const current = status();
        if (current === last) return;
        last = current;
        untrack(check);
      });
    });
    // After the caller's save has released `saving`: read the state the subscription started from.
    void Promise.resolve().then(check);
  }
  /**
   * Owners call this (or are torn down): stops following a pending application,
   * releases its stream, and invalidates in-flight loads and saves, so a late
   * Apply reply cannot start a new follower or publish into an abandoned editor.
   */
  dispose(): void {
    this.#generation++;
    this.saving = false;
    this.loading = false;
    this.#following?.stop();
  }
  constructor() {
    // Components own their controllers; outside component setup the owner calls `dispose`.
    try { onDestroy(() => this.dispose()); } catch { /* Not created during component setup. */ }
  }

  async request(request: NativeControlRequest): Promise<NativeControlResponse> {
    return (await clientCall(this.machineId, { command: "omp.control", profile: this.profile, request })).result;
  }
  async load(machineId: string, profile: string) {
    // Same-target discovery must not invalidate the authoritative response of an in-flight save.
    if (untrack(() => this.saving && this.machineId === machineId && this.profile === profile)) return;
    const generation = ++this.#generation;
    // Another target: an application followed for the previous one no longer concerns this editor.
    if (this.#following && (this.machineId !== machineId || this.profile !== profile)) this.#following.stop();
    this.machineId = machineId;
    this.profile = profile;
    const previous = untrack(() => this.snapshot);
    this.error = "";
    // A target/reload supersedes its old save without letting that save clear a new one.
    this.saving = false;
    this.loading = true;
    try {
      const result = await untrack(() => this.request({ action: "settings" }));
      if (generation !== this.#generation) return;
      if (result.kind !== "settings") throw new Error("The machine returned an unexpected settings result.");
      if (result.data.profile !== profile) throw new Error("The machine returned settings for a different profile.");
      // An overlapping save/read already published a newer native observation.
      if (this.snapshot === previous) this.snapshot = result.data;
    } catch (error) {
      if (generation === this.#generation) {
        this.error = error instanceof Error ? error.message : String(error);
        if (this.snapshot === previous) this.snapshot = null;
      }
    } finally {
      if (generation === this.#generation) this.loading = false;
    }
  }
  async apply(scope: NativeSettingScope, change: NativeSettingChange): Promise<boolean> {
    if (!this.snapshot || this.loading || this.saving) return false;
    const setting = this.snapshot.settings.find(setting => setting.key === change.key);
    if (!setting || !supportsSetting(setting) || setting.locked || (scope === "global" && !setting.portable)) {
      this.error = setting?.locked || "This setting cannot be changed in the selected scope.";
      return false;
    }
    const trust = setting.requires_trust === true || requiresSettingTrust(change.key, change.op === "set" ? change.value : null);
    if (trust && !window.confirm("Trust this configuration? Its extensions, hooks and commands run with your permissions.")) return false;
    const generation = this.#generation;
    this.saving = true;
    this.error = "";
    try {
      const result = await this.request({ action: "apply", scope, changes: [change], expected: this.snapshot.revision, trust });
      if (generation !== this.#generation) return false;
      if (result.kind !== "settings") throw new Error("The machine returned an unexpected settings result.");
      if (result.data.profile !== this.profile) throw new Error("The machine returned settings for a different profile.");
      this.snapshot = result.data;
      const saved = result.data.settings.find(setting => setting.key === change.key);
      if (!saved) throw new Error("The installed runtime no longer reports the saved setting. Reload before retrying.");
      if (saved.error || ["drift", "incompatible"].includes(saved.status)) {
        this.error = saved.error || "The preference was retained but has not been applied by the native runtime. Reload to review its status.";
        return false;
      }
      // Accepted and durable; the machine applies it in the background.
      if (saved.status === "pending") this.#followApplication(change.key);
      return true;
    } catch (error) {
      if (generation === this.#generation) this.error = error instanceof Error ? error.message : String(error);
      return false;
    } finally {
      if (generation === this.#generation) this.saving = false;
    }
  }
  async resolve(change: NativeSettingChange): Promise<boolean> {
    if (!this.snapshot || this.loading || this.saving) return false;
    const setting = this.snapshot.settings.find(setting => setting.key === change.key);
    if (!setting || !supportsSetting(setting) || setting.locked || setting.sensitive || !setting.portable || setting.requires_trust || requiresSettingTrust(change.key, change.op === "set" ? change.value : null)) {
      this.error = setting?.locked || "This setting cannot be globally resolved on this machine.";
      return false;
    }
    const generation = this.#generation;
    this.saving = true;
    this.error = "";
    try {
      const result = await this.request({ action: "sync_resolve", change });
      if (generation !== this.#generation) return false;
      if (result.kind !== "settings") throw new Error("Unexpected conflict resolution result.");
      if (result.data.profile !== this.profile) throw new Error("The machine returned settings for a different profile.");
      this.snapshot = result.data;
      const saved = result.data.settings.find(setting => setting.key === change.key);
      if (!saved) throw new Error("The installed runtime no longer reports the resolved setting. Reload before retrying.");
      if (saved.error || ["drift", "incompatible"].includes(saved.status)) {
        this.error = saved.error || "The resolution was retained but has not been applied by the native runtime.";
        return false;
      }
      // Accepted and durable; the machine applies it in the background.
      if (saved.status === "pending") this.#followApplication(change.key);
      return true;
    } catch (error) {
      if (generation === this.#generation) this.error = error instanceof Error ? error.message : String(error);
      return false;
    } finally {
      if (generation === this.#generation) this.saving = false;
    }
  }
}
