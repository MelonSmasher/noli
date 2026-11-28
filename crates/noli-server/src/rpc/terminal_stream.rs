//! The `terminal` stream: one PTY's output pushed as it is read, resumable
//! by byte offset, with its input progress and line discipline.
//!
//! Like T3 Code's terminal attach (MIT, Copyright (c) 2026 T3 Tools Inc.),
//! it subscribes before it reads, and output is coalesced by draining
//! whatever is there on each wake rather than by a timer. Unlike it, a
//! reconnect resumes `after` the last byte rendered instead of redrawing a
//! full snapshot, and the PTY's bounded ring is the only backlog: credit
//! stops the sender, never the PTY, and a client that falls behind the ring
//! gets `reset{pruned}`.

use std::time::Instant;

use noli_ui_api::{
    Cursor, ErrorClass, Retry, StreamItem, TerminalDiscipline, TerminalInputState, TerminalItem,
};
use noli_wire::{ServerMessage, StreamEnd};

use super::requests::error;
use super::streams::{Stop, StreamCtx, failed};
use crate::terminal::{Chunk, InputReport};

/// Most output bytes in one frame (T3's per-stream window, applied per frame).
const FRAME_BYTES: usize = 64 * 1024;

pub(super) async fn run(ctx: &StreamCtx, terminal_id: &str, after: Option<Cursor>) -> Stop {
    let attachment = match ctx.shared.runtime.terminals.attach(terminal_id) {
        Ok(attachment) => attachment,
        Err(e) => return failed(e.to_ui("")),
    };
    // Everything that changes after this wakes the stream.
    let mut pulse = attachment.subscribe();
    pulse.borrow_and_update();
    let mut cursor = after.map(|c| c.0);
    let mut sent: Option<TerminalInputState> = None;
    loop {
        if attachment.closed() {
            // Closed by `terminal.close`, an archive or shutdown.
            return failed(error(
                ErrorClass::Input,
                "terminal.missing",
                "This terminal is closed or does not exist.",
                "",
                Retry::Never,
            ));
        }
        let mut deadline = None;
        while ctx.credit.available() {
            // Progress is taken first, so the output read next covers
            // everything it describes even while the PTY keeps printing.
            let report = attachment.input_state(Instant::now());
            deadline = report.deadline;
            let chunk = match attachment.read_from(cursor, FRAME_BYTES) {
                Ok(chunk) => chunk,
                Err(e) => return failed(e.to_ui("")),
            };
            let mut items = compose(report, chunk, || attachment.discipline(), &mut cursor, &mut sent);
            let offset = cursor.unwrap_or_default();
            let exited = attachment.exited_and_drained(offset);
            if exited {
                items.push(TerminalItem::Exited { offset: Cursor(offset) });
            }
            if items.is_empty() {
                break;
            }
            let items = items.into_iter().map(StreamItem::Terminal).collect();
            let frame = match noli_wire::encode(&ServerMessage::Items { id: ctx.id, items }) {
                Ok(frame) => frame,
                Err(e) => {
                    return failed(error(
                        ErrorClass::Internal,
                        "stream.encode",
                        format!("The terminal stream could not be encoded: {e}"),
                        "",
                        Retry::Reconnect,
                    ));
                }
            };
            tokio::select! {
                sent = ctx.out.send(frame) => if sent.is_err() { return Stop::Closed },
                () = ctx.cancel.cancelled() => return Stop::End(StreamEnd::Cancelled),
            }
            ctx.credit.take();
            if exited {
                return Stop::End(StreamEnd::Completed);
            }
        }
        let settle = async {
            match deadline {
                Some(at) => tokio::time::sleep_until(tokio::time::Instant::from_std(at)).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            () = ctx.cancel.cancelled() => return Stop::End(StreamEnd::Cancelled),
            () = ctx.credit.granted.notified() => {}
            // The attachment keeps the sender alive, so this never fails.
            _ = pulse.changed() => {}
            () = settle => {}
        }
    }
}

/// The items of one frame: the output read after `cursor`, then the input
/// state if it covers that output and changed. `discipline` is called only
/// after the output was read, so the state's discipline is never older
/// than output already sent (the reader samples termios after each read).
fn compose(
    report: InputReport,
    chunk: Chunk,
    discipline: impl FnOnce() -> TerminalDiscipline,
    cursor: &mut Option<u64>,
    sent: &mut Option<TerminalInputState>,
) -> Vec<TerminalItem> {
    let mut items = Vec::with_capacity(3);
    match chunk {
        Chunk::Empty => {}
        Chunk::Output { end, data, fence, discipline } => {
            *cursor = Some(end);
            items.push(TerminalItem::Output { offset: Cursor(end), data, echo_fence: fence, discipline });
        }
        Chunk::Reset { reason, end, data } => {
            *cursor = Some(end);
            items.push(TerminalItem::Reset { reason, offset: Cursor(end), data });
        }
    }
    // A frame capped below `through` sends the state with a later one.
    if cursor.unwrap_or_default() >= report.through {
        let state = TerminalInputState { discipline: discipline(), ..report.state };
        if *sent != Some(state) {
            items.push(TerminalItem::Input(state));
            *sent = Some(state);
        }
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    const ECHO: TerminalDiscipline = TerminalDiscipline { canonical: true, echo: true, echo_erase: true, erase: Some(0x7f) };
    const HIDDEN: TerminalDiscipline = TerminalDiscipline { echo: false, ..ECHO };

    fn report(through: u64) -> InputReport {
        InputReport {
            state: TerminalInputState { accepted: 1, delivered: 1, settled: 0, muted: 0, discipline: ECHO },
            deadline: None,
            through,
        }
    }

    #[test]
    fn input_discipline_is_sampled_after_the_output_it_follows() {
        // Progress was taken while the PTY still echoed; then the program
        // ran `stty -echo` and printed its prompt before the output read.
        let prompt = Chunk::Output { end: 10, data: "Password: ".into(), fence: 1, discipline: HIDDEN };
        let (mut cursor, mut sent) = (Some(0), None);
        let mut sampled = false;
        let items = compose(report(0), prompt, || { sampled = true; HIDDEN }, &mut cursor, &mut sent);
        assert!(sampled);
        let [TerminalItem::Output { discipline: output, .. }, TerminalItem::Input(state)] = items.as_slice() else {
            panic!("{items:?}");
        };
        assert!(!output.echo);
        assert!(!state.discipline.echo, "the frame's input item reports the stale echo mode");
        assert_eq!((state.accepted, state.delivered, state.settled), (1, 1, 0), "progress is unchanged");
        assert_eq!(cursor, Some(10));
        // An unchanged state isn't sent again; a capped frame waits for the rest.
        assert!(compose(report(0), Chunk::Empty, || HIDDEN, &mut cursor, &mut sent).is_empty());
        let partial = Chunk::Output { end: 12, data: "ab".into(), fence: 1, discipline: HIDDEN };
        let items = compose(report(20), partial, || panic!("not sampled for a capped frame"), &mut cursor, &mut sent);
        assert!(matches!(items.as_slice(), [TerminalItem::Output { .. }]), "{items:?}");
    }
}
