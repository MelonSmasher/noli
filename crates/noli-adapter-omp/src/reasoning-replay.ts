// Run before native history conversion: private foreign reasoning must not
// become ordinary assistant text when switching to a signing Anthropic model.
type Block = { type: string; thinkingSignature?: unknown };
type Message = { role: string; api?: string; provider?: string; model?: string; content?: unknown };
type Model = { id: string; api: string; provider: string; compat?: { signingEndpoint?: boolean } };
type API = { on(event: "context", handler: (event: { messages: Message[] }, ctx: { model?: Model }) => { messages: Message[] } | undefined): void };

export function replayMessages(messages: Message[], model: Model | undefined): Message[] {
  if (model?.api !== "anthropic-messages" || !model.compat?.signingEndpoint) return messages;
  let changed = false;
  const result: Message[] = [];
  for (const message of messages) {
    if (message.role !== "assistant" || !Array.isArray(message.content)) {
      result.push(message);
      continue;
    }
    const sameModel = message.api === model.api && message.provider === model.provider && message.model === model.id;
    const content = message.content.filter((block: Block) => {
      if (block.type !== "thinking" && block.type !== "redactedThinking") return true;
      if (!sameModel) return false;
      if (block.type === "redactedThinking") return true;
      return typeof block.thinkingSignature === "string" && block.thinkingSignature.trim().length > 0;
    });
    if (content.length === message.content.length) result.push(message);
    else {
      changed = true;
      if (content.length) result.push({ ...message, content });
    }
  }
  return changed ? result : messages;
}

export default function reasoningReplay(pi: API): void {
  pi.on("context", (event, ctx) => {
    const messages = replayMessages(event.messages, ctx.model);
    return messages === event.messages ? undefined : { messages };
  });
}
