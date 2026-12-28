use busbar_core::{Usage, sse::SseEvent};

/// Stateful, per-stream event translator.
///
/// `feed` receives one parsed upstream event (including the `[DONE]` sentinel)
/// and returns zero or more downstream events. `finish` is called exactly once
/// when the upstream body ends (EOF or error) and must emit any terminal framing
/// the client protocol requires but upstream never sent.
pub trait StreamTranslator: Send {
    fn feed(&mut self, ev: SseEvent) -> Vec<SseEvent>;
    fn finish(&mut self) -> Vec<SseEvent>;
    /// True while a translated terminal event is waiting for its upstream usage trailer.
    fn completion_pending(&self) -> bool {
        false
    }
    /// Usage observed so far, if the upstream reported any.
    fn usage(&self) -> Option<Usage> {
        None
    }
}
