//! Messages exchanged between the shimmer progress front-end and its
//! render worker thread.

/// Messages from main thread to worker
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShimmerWorkerMessage {
    Update {
        phase_name: String,
        percent: i32,
        count: u64,
    },
    FinishPhase,
    Stop,
}

/// Messages from worker to main thread
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShimmerMainMessage {
    Stopped,
}
