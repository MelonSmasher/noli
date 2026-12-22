import { isSshRemoteUrl } from "@noli/shared/sourceControl";
import { parseGitRemoteHost } from "@noli/source-control-core/shared/definition";
import {
  checkoutProfile,
  type CheckoutTarget,
  type ResolveCheckout,
} from "@noli/source-control-core/server/SourceControlHost";
import type { SourceControlDriverInstance } from "@noli/source-control-core/server/driver";
import type { SourceControlProviderContext } from "@noli/source-control-core/server/SourceControlProvider";
import * as Effect from "effect/Effect";
import * as Stream from "effect/Stream";

type Methods<A> = {
  [
    K in keyof A as NonNullable<A[K]> extends (...args: never[]) => unknown ? K : never
  ]-?: NonNullable<A[K]> extends (...args: infer Args) => infer Result
    ? Args[0] extends { cwd: string }
      ? Result extends Stream.Stream<void>
        ? K extends "changeRequestEvents"
          ? "events"
          : never
        : (input: Args[0]) => CheckoutTarget
      : null
    : never;
};

const checkout = ({ cwd }: { cwd: string }): CheckoutTarget => ({ cwd });
const server = ({ cwd, host }: { cwd: string; host?: string }): CheckoutTarget => ({ cwd, host });
function remote(
  input: { cwd: string; context?: SourceControlProviderContext },
  selector?: string,
  host?: string,
): CheckoutTarget {
  const explicit =
    selector && (/^https?:\/\//i.test(selector) || isSshRemoteUrl(selector)) ? selector : undefined;
  const url = explicit ?? input.context?.remoteUrl;
  return {
    cwd: input.cwd,
    host:
      host ??
      (explicit ? undefined : input.context?.requestedHost) ??
      (url ? parseGitRemoteHost(url)?.host : undefined),
    purpose: url && isSshRemoteUrl(url) ? "ssh" : undefined,
  };
}

// Identity refinement delegates to resolveContext. Pure helpers and cache eviction
// have no account. Every other operation must declare its destination here.
const sourceRoutes: Methods<SourceControlDriverInstance["sourceControl"]> = {
  headBranchProbe: null,
  repositoryNameFromRemoteUrl: null,
  refineRepositoryIdentity: null,
  readChangeRequestTemplate: checkout,
  recordBranchBase: checkout,
  resolveLink: ({ cwd, url }) => ({ cwd, host: url.host }),
  resolveRemoteWebHost: remote,
  createsChangeRequestsIn: remote,
  privateChangeRequestRemote: remote,
  listChangeRequests: (input) => remote(input, input.repository),
  getChangeRequest: (input) => remote(input, input.reference),
  checkoutChangeRequest: (input) => remote(input, input.reference),
  createChangeRequest: remote,
  getDefaultBranch: remote,
  getRepositoryCloneUrls: (input) => remote(input, input.repository, input.host),
  publishHost: checkout,
  createRepository: (input) => ({
    ...remote({ cwd: input.cwd }, input.repository, input.host),
    purpose: "publish",
  }),
};

const pullRequestsRoutes: Methods<NonNullable<SourceControlDriverInstance["pullRequests"]>> = {
  withVerifiedCredential: server,
  getRoutingIdentity: server,
  mergeMessageRewrite: null,
  repositoryKey: null,
  servesHost: null,
  getViewer: server,
  listChangeRequests: server,
  listChangeRequestsAcross: server,
  listChangeRequestStats: server,
  getChangeRequestChecks: server,
  getChangeRequest: server,
  forgetChangeRequestReads: null,
  getChangeRequestPreview: server,
  getChangeRequestSummary: server,
  getChangeRequestWatchFingerprint: server,
  changeRequestEvents: "events",
  getChangeRequestStack: server,
  linkChangeRequestStack: server,
  getChangeRequestArtifacts: server,
  getChangeRequestActivity: server,
  getReviewThreadComments: server,
  getViewerPermissions: server,
  getDiff: server,
  getDiffFilePaths: server,
  getDiffFileContents: server,
  getFilesViewed: server,
  getFileStats: server,
  setFilesViewed: server,
  getFileRevisions: server,
  runAction: server,
  getCheckLogs: server,
  rerunChecks: server,
  updateChangeRequest: server,
  comment: server,
  updateComment: server,
  submitReview: server,
  listReviewerCandidates: server,
  setReviewerRequest: server,
  listLabelCandidates: server,
  listRepositoryLabels: server,
  searchRepositoryAuthors: server,
  searchRepositoryReferences: server,
  setLabels: server,
  replyToThread: server,
  setReaction: server,
  setThreadResolution: server,
};
const issuesRoutes: Methods<NonNullable<SourceControlDriverInstance["issues"]>> = {
  getViewer: server,
  listIssues: server,
  getIssue: server,
  getIssueLink: server,
  getIssueSummaries: server,
  getComments: server,
  create: server,
  comment: server,
  update: server,
  setState: server,
  setReaction: server,
  listTemplates: server,
  listCandidates: server,
};

// The table checks each adapter's real first argument. Erase its type only while
// installing the wrappers, leaving optional operations absent when unsupported.
function routeMethods<A extends object>(
  api: A,
  routes: Methods<A>,
  resolve: (target: CheckoutTarget) => ReturnType<ResolveCheckout>,
): A {
  const result = { ...api };
  for (const name of Object.keys(routes) as Array<keyof Methods<A> & keyof A>) {
    const route = routes[name] as ((input: unknown) => CheckoutTarget) | "events" | null;
    if (!route || !api[name] || route === "events") continue;
    const call = api[name] as (
      input: unknown,
      ...rest: unknown[]
    ) => Effect.Effect<unknown, unknown, unknown> | undefined;
    Object.assign(result, {
      [name]: (input: unknown, ...rest: unknown[]) => {
        const operation = call.call(api, input, ...rest);
        if (operation === undefined) return undefined;
        // oxlint-disable-next-line effecttsgo/any-unknown-in-error-context -- The route table preserves the original error and environment for each method.
        return Effect.provideServiceEffect(operation, checkoutProfile, resolve(route(input)));
      },
    });
  }
  return result;
}

export function routeDriver(
  driver: SourceControlDriverInstance,
  select: ResolveCheckout,
): SourceControlDriverInstance {
  const resolve = (target: CheckoutTarget) => select(driver.sourceControl.kind, target);
  const events = driver.pullRequests?.changeRequestEvents;
  const media = driver.fetchMedia;
  return {
    ...driver,
    sourceControl: routeMethods(driver.sourceControl, sourceRoutes, resolve),
    pullRequests: driver.pullRequests
      ? {
          ...routeMethods(driver.pullRequests, pullRequestsRoutes, resolve),
          ...(events
            ? {
                changeRequestEvents: (input: Parameters<typeof events>[0]) =>
                  Stream.unwrap(
                    Effect.map(resolve(server(input)), (identity) =>
                      Stream.provideService(events(input), checkoutProfile, identity),
                    ),
                  ),
              }
            : {}),
        }
      : null,
    ...(driver.issues ? { issues: routeMethods(driver.issues, issuesRoutes, resolve) } : {}),
    ...(media
      ? {
          fetchMedia: (input: Parameters<typeof media>[0]) =>
            input.cwd === undefined
              ? media(input)
              : Effect.provideServiceEffect(
                  media(input),
                  checkoutProfile,
                  resolve({ cwd: input.cwd }),
                ),
        }
      : {}),
  };
}
