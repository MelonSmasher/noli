# Agent instructions

Before changing server, client, gateway, mesh or UI code, read and follow [PERFORMANCE.md](PERFORMANCE.md). Its rules are mandatory for new features:

- acknowledge acceptance, not completion
- make the UI optimistic
- never hold a lock across slow work
- keep blocking work off async workers
- give every SQLite database one writer, a read-only reader pool and an off-writer checkpointer; keep pure reads off the writer
- keep mesh cost proportional to new data
- preserve the cached prompt prefix
- make loops event-driven and idle at rest
- bound every log

Run its review checklist and add the regression test it asks for.

## UI rules

- **The timeline is for reading; the message dock is for input.** The timeline is a record of what happened. It is for reflection and consuming information and never contains decision controls: no approve/deny buttons, forms, pickers or confirmations. Anything that needs the user's decision (agent questions, forge or tool approvals, confirmations) is prompted in the message dock, queued there when there are several, and kept server-side so it survives thread switches and restarts.
- The timeline shows the resulting action as a compact, read-only row that names the actual change (for example "Created issue #245" with the forge's logo) and its outcome. Consecutive rows of the same kind within a turn are grouped. A pending item may link to or focus its dock prompt, but never accepts input itself.
- When nothing needs deciding (for example, a write auto-approved by policy), show only the action row: no approval UI anywhere.
