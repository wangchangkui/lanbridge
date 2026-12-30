use serde::Serialize;
use tokio::sync::broadcast;

#[derive(Clone, Debug)]
pub struct SseEvent {
    pub event: String,
    pub data: String,
}

impl SseEvent {
    pub fn to_sse_frame(&self) -> String {
        format!("event: {}\ndata: {}\n\n", self.event, self.data)
    }
}

#[derive(Clone)]
pub struct EventBus {
    tx: broadcast::Sender<SseEvent>,
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new(256)
    }
}

impl EventBus {
    pub fn new(capacity: usize) -> Self {
        let (tx, _rx) = broadcast::channel(capacity);
        Self { tx }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<SseEvent> {
        self.tx.subscribe()
    }

    pub fn publish<T: Serialize>(&self, event_type: &str, payload: &T) {
        let data = serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_string());
        let _ = self.tx.send(SseEvent {
            event: event_type.to_string(),
            data,
        });
    }
}
