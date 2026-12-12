/**
 * The desktop's half of discovery: its check cadence and the translated wording of the shared
 * feed's failures (`@noli/shared/updateFeed`).
 */
import * as Schema from "effect/Schema";
import { msg } from "gt-i18n";

import type { DesktopUpdateOffer } from "@noli/contracts";
import * as UpdateFeed from "@noli/shared/updateFeed";
import {
  UpdateManifestError,
  type UpdateTarget,
  type VerifiedOffer,
} from "@noli/shared/updateManifest";

import { m } from "../i18n/messages.ts";

export const CADENCE_MS = 6 * 60 * 60 * 1000;
const FIRST_RETRY_MS = 15 * 60 * 1000;

export class UpdateFetchError extends Schema.TaggedError<UpdateFetchError>()("UpdateFetchError", {
  message: Schema.String,
  /** The server asked to wait this long before checking again. */
  retryAfterMs: Schema.NullOr(Schema.Number),
}) {}

export const isUpdateFetchError = Schema.is(UpdateFetchError);
const isUpdateManifestError = Schema.is(UpdateManifestError);

export const fetchError = (message: string, retryAfterMs: number | null = null) =>
  new UpdateFetchError({ message, retryAfterMs });

export const overLimitMessage = () => m(msg("The update feed exceeded the allowed download size."));

/** A refusal from the release checks, named by its stable code. */
export const refusedReleaseMessage = (code: string) =>
  m(msg`The latest release did not pass Noli's checks (${{ code }}).`);

function feedMessage(error: UpdateFeed.UpdateFeedError): string {
  switch (error.code) {
    case "qualification_incomplete":
      return m(msg("Qualification needs an API URL, web URL and throwaway public key."));
    case "qualification_origin":
      return m(msg`The qualification feed must use one ${{ origin: "http://127.0.0.1" }} origin.`);
    case "unreachable":
      return m(
        msg(
          "Could not reach the desktop update feed. Check your internet connection and try again.",
        ),
      );
    case "redirect":
      return m(msg("The update feed returned a disallowed redirect."));
    case "rate_limited":
      return m(msg("GitHub has rate-limited desktop update checks. Try again later."));
    case "http_status":
      return m(
        msg`The desktop update feed returned HTTP ${{ status: String(error.status ?? 0) }}.`,
      );
    case "over_limit":
      return overLimitMessage();
    case "interrupted":
      return m(msg("The update download was interrupted. Try again."));
  }
}

/** Rewords a shared feed failure; anything else passes through. */
const translated = (error: unknown) =>
  UpdateFeed.isUpdateFeedError(error) ? fetchError(feedMessage(error), error.retryAfterMs) : error;

/** 15 minutes doubling per failure, capped at 6 hours and never shorter than the server asked. */
export function retryDelayMs(failures: number, retryAfterMs: number | null): number {
  const backoff = FIRST_RETRY_MS * 2 ** Math.min(Math.max(failures - 1, 0), 5);
  return Math.max(Math.min(backoff, CADENCE_MS), Math.min(retryAfterMs ?? 0, CADENCE_MS));
}

/** The production feed, or the qualification feed when explicitly enabled. */
export function configuredFeed(
  currentVersion: string,
  env: Readonly<Record<string, string | undefined>>,
): UpdateFeed.UpdateFeed {
  try {
    return UpdateFeed.configuredFeed(currentVersion, env);
  } catch (error) {
    throw translated(error);
  }
}

/** `UpdateFeed.feedGet`, failing with a translated `UpdateFetchError`. */
export async function feedGet(
  feed: UpdateFeed.UpdateFeed,
  rawUrl: string,
  limit: number,
  signal: AbortSignal,
) {
  try {
    return await UpdateFeed.feedGet(feed, rawUrl, limit, signal);
  } catch (error) {
    throw translated(error);
  }
}

export interface DiscoveredOffer {
  readonly view: DesktopUpdateOffer;
  /** Null for a link-only offer. */
  readonly payload: VerifiedOffer | null;
}

/** Reads release metadata only; returns null when nothing newer is published. */
export async function discover(
  feed: UpdateFeed.UpdateFeed,
  currentVersion: string,
  target: UpdateTarget | null,
  canInstall: boolean,
): Promise<DiscoveredOffer | null> {
  try {
    const found = await UpdateFeed.discoverRelease(feed, currentVersion, target);
    if (found === null) return null;
    const { release, payload } = found;
    return {
      view: {
        id: payload?.offerId ?? `release:${release.tag}`,
        version: release.version,
        tag: release.tag,
        releaseUrl: release.releaseUrl,
        publishedMs: release.publishedMs,
        selfInstall: canInstall && payload !== null,
      },
      payload,
    };
  } catch (error) {
    if (UpdateFeed.isUpdateFeedError(error)) throw translated(error);
    if (isUpdateManifestError(error)) throw fetchError(refusedReleaseMessage(error.code));
    throw fetchError(error instanceof Error ? error.message : String(error));
  }
}
