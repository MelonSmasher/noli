use tokio_util::sync::CancellationToken;

use crate::canonical::GatewayError;
use crate::provider::Deadline;

pub(super) async fn guarded<T>(
    cancel: &CancellationToken,
    deadline: impl Into<Deadline>,
    future: impl Future<Output = T>,
) -> Result<T, GatewayError> {
    let deadline = deadline.into();
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(GatewayError::Cancelled),
        result = future => Ok(result),
        _ = deadline.wait() => Err(match deadline.error() {
            crate::provider::ProviderError::Timeout { phase } => GatewayError::Timeout { phase },
            _ => unreachable!(),
        }),
    }
}

pub(super) struct CancelOnDrop(pub CancellationToken);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canonical::TimeoutPhase;
    #[tokio::test]
    async fn ready_completion_wins_expired_phase_but_security_cancellation_wins_delivery() {
        let cancel = CancellationToken::new();
        let deadline = Deadline::at(tokio::time::Instant::now(), TimeoutPhase::StreamIdle);
        assert_eq!(guarded(&cancel, deadline, async { 7 }).await, Ok(7));
        cancel.cancel();
        assert_eq!(guarded(&cancel, deadline, async { 7 }).await, Err(GatewayError::Cancelled));
    }
}
