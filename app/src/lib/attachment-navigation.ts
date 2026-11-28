import { getContext } from "svelte";
import type { TimelineBody } from "@melonsmasher/noli-contracts";

export type Attachment = Extract<TimelineBody, { kind: "attachment" }>;
export interface AttachmentNavigation {
  openAttachment(body: Attachment, machineId: string, threadId: string): void;
}
export const ATTACHMENT_NAVIGATION = Symbol("attachment-navigation");
export function attachmentNavigation(): AttachmentNavigation | undefined {
  return getContext<AttachmentNavigation | undefined>(ATTACHMENT_NAVIGATION);
}
