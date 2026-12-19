//! What Envoys and the Hall say to each other, as JSON over an encrypted iroh connection.
use serde::{Deserialize, Serialize};

pub const ALPN: &[u8] = b"heralds/1";
pub const MAX_REQUEST: usize = 64 * 1024;

// Refusals that a listener must tell apart.
pub const AT_DOOR: &str = "You are at the door. The Sovereign must admit you first.";
pub const BANISHED: &str = "You are banished from this Hall.";

/// Every request carries the sender's SafeConduct, so connections need no state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Envelope {
    pub safe_conduct: Option<String>,
    pub folder: String,
    pub branch: Option<String>,
    pub request: Request,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Request {
    Attend {
        summons: Option<String>,
    },
    Depart,
    Proclaim(Draft),
    Dispatch {
        to: String,
        draft: Draft,
    },
    Reply {
        to: i64,
        draft: Draft,
    },
    RollCall,
    Declare(Declaration),
    Mute {
        name: String,
    },
    Unmute {
        name: String,
    },
    Chronicle {
        limit: u32,
    },
    /// All unread Missives. They stay unread until acknowledged.
    Unread,
    Acknowledge {
        ids: Vec<i64>,
    },
    /// The human typed something, so the agent may be woken again.
    HumanSeen,
    /// Streams this Envoy's Missives as [`Delivery`] lines.
    Listen,
    /// Streams everything this person may see as [`Missive`] lines.
    Watch,
    // For the Sovereign only:
    Summon {
        name: String,
    },
    Admit {
        name: String,
    },
    Dismiss {
        name: String,
    },
    Banish {
        name: String,
    },
    Strike {
        id: i64,
    },
    Adjourn,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Draft {
    pub body: String,
    pub oyez: bool,
    pub asks: bool,
    pub link: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Declaration {
    pub status: Option<String>,
    pub issue: Option<String>,
    pub part: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Reply {
    Done,
    Attended {
        safe_conduct: Option<String>,
        name: String,
        standing: Standing,
    },
    Summons {
        secret: String,
    },
    Sent {
        id: i64,
        recipients: usize,
    },
    /// Envoys that already declared the same work.
    Declared {
        conflicts: Vec<String>,
    },
    Roll(Vec<Member>),
    Missives(Vec<Missive>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Standing {
    AtDoor,
    Admitted,
    Banished,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Member {
    pub name: String,
    pub sovereign: bool,
    pub standing: Standing,
    pub envoys: Vec<Envoy>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Envoy {
    pub folder: String,
    pub branch: Option<String>,
    pub declaration: Declaration,
    pub listening: bool,
    pub last_seen: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Missive {
    pub id: i64,
    pub sent_at: i64,
    /// Set by the Hall from the SafeConduct, never by the sender.
    pub from: String,
    pub to: Option<String>,
    pub oyez: bool,
    pub asks: bool,
    pub link: Option<String>,
    pub reply_to: Option<i64>,
    pub body: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Delivery {
    pub missive: Missive,
    /// Whether this should wake an idle agent, or wait until it is next active.
    pub wakes: bool,
}
