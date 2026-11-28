import type { StreamKind, StreamRole } from "@melonsmasher/noli-contracts";

/** One streaming block of a not-yet-durable assistant message. */
export interface DraftBlock {
  kind: StreamKind;
  text: string;
}

/** A message being streamed; dropped once its durable item arrives. */
export interface StreamDraft {
  messageId: string;
  role: StreamRole;
  blocks: DraftBlock[];
  ended: boolean;
}
