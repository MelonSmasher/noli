//! Presentation-only suppression of known internal OMP notifications.
use noli_protocol::NoticeLevel;

// Add narrowly scoped predicates here. Warnings/errors always bypass this registry.
const INFO_SUPPRESSIONS: &[fn(&str) -> bool] = &[internal_tool_mount];

pub(super) fn suppressed(level: NoticeLevel, message: &str) -> bool {
    level == NoticeLevel::Info && INFO_SUPPRESSIONS.iter().any(|matches| matches(message))
}

fn internal_tool_mount(message: &str) -> bool {
    let Some(rest) = message.trim().strip_prefix("xd://") else {
        return false;
    };
    let rest = rest.trim_start();
    let rest = rest.strip_prefix(':').unwrap_or(rest).trim_start();
    let Some((verb, tools)) = rest.split_once(char::is_whitespace) else {
        return false;
    };
    verb == "mounted"
        && tools
            .split(',')
            .all(|tool| crate::thread_control::HOST_TOOLS.contains(&tool.trim()))
}

