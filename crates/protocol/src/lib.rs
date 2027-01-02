//! Messages exchanged over the agent WebSocket.

pub const MAX_PARALLELISM: u8 = 32;

fn serial() -> u8 {
    1
}
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Profile {
    pub id: String,
    pub model: String,
    pub operation: String,
    pub streaming: bool,
    pub resource_group: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FromAgent {
    Hello {
        profiles: Vec<Profile>,
        #[serde(default = "serial")]
        max_parallelism: u8,
        name: String,
    },
    Heartbeat {
        idle: bool,
        warm: Vec<String>,
        reason: String,
    },
    Ready {
        id: String,
    },
    Reject {
        id: String,
        reason: String,
    },
    Start {
        id: String,
        status: u16,
    },
    Chunk {
        id: String,
        data: String,
    },
    Done {
        id: String,
    },
    Interrupted {
        id: String,
        reason: String,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToAgent {
    Offer {
        id: String,
        profile: String,
        timeout_ms: u64,
    },
    Run {
        id: String,
        payload: String,
    },
    Cancel {
        id: String,
    },
    Ack {
        id: String,
    },
    Renew {
        id: String,
    },
}
