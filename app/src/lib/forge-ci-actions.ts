import type { ForgeApprovalSubject, ForgeCiAction, ForgeCiJob, ForgeCiRun, ForgeFreshness, ForgeReadOwner } from "@melonsmasher/noli-contracts";

export type CiControl = { label: string; action: ForgeCiAction; destructive?: boolean; highest?: boolean };
export function ciApprovalSubject(owner: ForgeReadOwner): ForgeApprovalSubject {
  return owner.type === "thread" ? { kind: "thread", thread_id: owner.thread_id } : { kind: "repository_human", repository: owner.repository };
}
export function ciControls(run: ForgeCiRun | undefined, job: ForgeCiJob | undefined, freshness: ForgeFreshness): CiControl[] {
  if (!run || freshness.state !== "fresh" || run.attempt !== run.latest_attempt || job?.retried) return [];
  const github = run.handle.repository.provider === "github";
  if (job) {
    if (github) return job.status === "completed" ? [{ label: "Retry job", action: { action: "retry_job", run, job } }] : [];
    if (job.status === "manual") return [{ label: "Play manual job", action: { action: "play_job", run, job }, highest: true }];
    if (["failed", "canceled", "success"].includes(job.status)) return [{ label: "Retry job", action: { action: "retry_job", run, job } }];
    if (["created", "pending", "running", "preparing", "waiting_for_resource", "scheduled"].includes(job.status)) return [{ label: "Cancel job", action: { action: "cancel_job", run, job }, destructive: true }];
    return [];
  }
  if (github && run.status === "completed") {
    const controls: CiControl[] = [{ label: "Retry run", action: { action: "retry_run", run, failed_only: false } }];
    if (["failure", "cancelled", "timed_out"].includes(run.conclusion ?? "")) controls.unshift({ label: "Retry failed jobs", action: { action: "retry_run", run, failed_only: true } });
    return controls;
  }
  // GitLab's pipeline retry reruns only failed or canceled jobs; it has no rerun-all.
  if (!github && ["failed", "canceled"].includes(run.status)) return [{ label: "Retry failed jobs", action: { action: "retry_run", run, failed_only: true } }];
  return ["queued", "in_progress", "waiting", "pending", "running", "created", "preparing", "scheduled", "manual", "waiting_for_resource"].includes(run.status)
    ? [{ label: "Cancel run", action: { action: "cancel_run", run }, destructive: true }] : [];
}
