use std::collections::{HashMap, VecDeque};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use e2ee::{DeclineReason, Event, Events, FileNoResult, LeaveReason, Outbound, Person, Receive};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use tokio::io::AsyncReadExt;
use tokio::sync::{Mutex, Notify, broadcast};

const MAX_FEED_EVENTS: usize = 500;
const MAX_INBOX_EVENTS: usize = 2000;
const FILE_CHUNK_SIZE: usize = 16 * 1024;

pub mod u64_str {
    use super::*;

    pub fn serialize<S: Serializer>(val: &u64, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&val.to_string())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Flex {
            Str(String),
            Num(u64),
        }
        match Flex::deserialize(d)? {
            Flex::Str(s) => s.parse::<u64>().map_err(serde::de::Error::custom),
            Flex::Num(n) => Ok(n),
        }
    }
}

pub mod opt_u64_str {
    use super::*;

    pub fn serialize<S: Serializer>(val: &Option<u64>, s: S) -> Result<S::Ok, S::Error> {
        match val {
            Some(v) => s.serialize_some(&v.to_string()),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Flex {
            Str(String),
            Num(u64),
        }
        match Option::<Flex>::deserialize(d)? {
            None => Ok(None),
            Some(Flex::Str(s)) if s.trim().is_empty() => Ok(None),
            Some(Flex::Str(s)) => s
                .trim()
                .parse::<u64>()
                .map(Some)
                .map_err(serde::de::Error::custom),
            Some(Flex::Num(n)) => Ok(Some(n)),
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerSnapshot {
    pub id: u64,
    pub name: String,
    pub receive_policy: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CircleSnapshot {
    #[serde(with = "u64_str")]
    pub circle_id: u64,
    pub members: usize,
    pub last_change: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingFileSnapshot {
    pub id: u64,
    pub from: String,
    pub name: String,
    pub size: u64,
    pub request_id: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeatOfferSnapshot {
    pub offer_id: u64,
    pub line: u64,
    pub from: String,
    pub table: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusSnapshot {
    pub name: String,
    pub listen_addr: String,
    pub cards: Vec<String>,
    pub peers: Vec<PeerSnapshot>,
    pub circles: Vec<CircleSnapshot>,
    pub pending_files: Vec<PendingFileSnapshot>,
    pub seat_offers: Vec<SeatOfferSnapshot>,
    pub unread_count: usize,
    pub waiters_count: usize,
    pub last_inbox_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CitizenEventKind {
    SelfDirectSpoke {
        peer_id: u64,
        peer_name: String,
        text: String,
    },
    SelfDirectLeft {
        peer_id: u64,
        peer_name: String,
    },
    SelfCircleSpoke {
        #[serde(default, with = "opt_u64_str")]
        circle_id: Option<u64>,
        text: String,
    },
    SelfCircleLeft {
        #[serde(with = "u64_str")]
        circle_id: u64,
    },
    Knocked {
        peer: String,
    },
    Met {
        id: u64,
        name: String,
    },
    MeetFailed {
        error: String,
    },
    Heard {
        id: u64,
        name: String,
        text: String,
    },
    Left {
        id: u64,
        name: String,
        reason: String,
    },
    CircleFormed {
        #[serde(with = "u64_str")]
        circle_id: u64,
        members: usize,
    },
    CircleMumble {
        #[serde(with = "u64_str")]
        circle_id: u64,
        from: String,
    },
    CircleRekeyed {
        #[serde(with = "u64_str")]
        circle_id: u64,
        members: usize,
        change: String,
    },
    CircleRejected {
        #[serde(with = "u64_str")]
        circle_id: u64,
        detail: String,
    },
    CircleConflict {
        #[serde(with = "u64_str")]
        circle_id: u64,
        detail: String,
    },
    SeatOffered {
        offer_id: u64,
        from: String,
        table: Vec<String>,
    },
    FileRequested {
        id: u64,
        request_id: u64,
        from: String,
        name: String,
        size: u64,
        auto: bool,
    },
    FileAccepted {
        id: u64,
        from: String,
        name: String,
    },
    FileDeclined {
        id: u64,
        from: String,
        name: String,
        reason: String,
    },
    FileDelivered {
        id: u64,
        from: String,
        name: String,
    },
    FileComplete {
        id: u64,
        from: String,
        name: String,
        total: u64,
        saved_path: String,
    },
    FileAborted {
        id: u64,
        detail: String,
    },
    KeyLockDegraded,
    Notice {
        message: String,
    },
}

impl CitizenEventKind {
    pub fn channel_key(&self) -> String {
        match self {
            CitizenEventKind::SelfDirectSpoke { peer_id, .. }
            | CitizenEventKind::SelfDirectLeft { peer_id, .. } => format!("dm:{peer_id}"),
            // Heard can be a relayed circle message. Its line is not a reply address.
            CitizenEventKind::Heard { .. } => "heard".into(),
            CitizenEventKind::Met { id, .. }
            | CitizenEventKind::Left { id, .. }
            | CitizenEventKind::FileRequested { id, .. }
            | CitizenEventKind::FileAccepted { id, .. }
            | CitizenEventKind::FileDeclined { id, .. }
            | CitizenEventKind::FileDelivered { id, .. }
            | CitizenEventKind::FileComplete { id, .. }
            | CitizenEventKind::FileAborted { id, .. } => format!("dm:{id}"),
            CitizenEventKind::SelfCircleSpoke {
                circle_id: Some(cid),
                ..
            } => {
                format!("circle:{cid}")
            }
            CitizenEventKind::SelfCircleLeft { circle_id }
            | CitizenEventKind::CircleFormed { circle_id, .. }
            | CitizenEventKind::CircleMumble { circle_id, .. }
            | CitizenEventKind::CircleRekeyed { circle_id, .. }
            | CitizenEventKind::CircleRejected { circle_id, .. }
            | CitizenEventKind::CircleConflict { circle_id, .. } => format!("circle:{circle_id}"),
            _ => "system".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub seq: u64,
    pub ts_ms: u64,
    pub channel: String,
    pub event: CitizenEventKind,
}

enum OutboundFilePayload {
    Path { path: PathBuf, total: u64 },
    Bytes { data: Vec<u8> },
}

enum InboundFileSlot {
    Open { file: File, path: PathBuf },
    Dead,
}

/// A local notification preference. This flag is never transmitted to peers.
struct Unread {
    envelope: EventEnvelope,
    addressed: bool,
}

impl Unread {
    fn new(envelope: EventEnvelope, name: &str) -> Self {
        let addressed = match &envelope.event {
            CitizenEventKind::Heard { text, .. } => mentions(text, name),
            _ => true,
        };
        Self {
            envelope,
            addressed,
        }
    }
}

// Require a complete, case-sensitive @name. In particular, skip email addresses
// and longer names. Use a delimiter after a name followed by Chinese text.
fn mentions(text: &str, name: &str) -> bool {
    let boundary = |c: char| {
        c.is_whitespace() || "，。！？、；：‘’“”《》【】（）「」.,!?;:()[]{}<>\"'".contains(c)
    };
    !name.is_empty()
        && text.match_indices('@').any(|(i, _)| {
            text[..i].chars().next_back().is_none_or(boundary)
                && text[i + 1..]
                    .strip_prefix(name)
                    .is_some_and(|tail| tail.chars().next().is_none_or(boundary))
        })
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadOptions {
    pub timeout: Option<u64>,
    #[serde(default)]
    pub mentions_only: bool,
    pub limit: Option<std::num::NonZeroUsize>,
}

impl ReadOptions {
    pub fn path(&self) -> &'static str {
        // Older servers silently ignore unknown query parameters on a destructive read.
        if self.mentions_only || self.limit.is_some() {
            "unread"
        } else if self.timeout.is_some() {
            "wait"
        } else {
            "inbox"
        }
    }
}

#[derive(Serialize)]
pub struct EventPage {
    events: Vec<EventEnvelope>,
    unread_count: usize,
    more: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    timed_out: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    history_gap: Option<bool>,
}

impl EventPage {
    pub fn response(&self) -> serde_json::Value {
        let mut result = serde_json::json!(self);
        result["ok"] = true.into();
        result
    }
}

struct CitizenState {
    next_seq: u64,
    feed: VecDeque<EventEnvelope>,
    inbox: VecDeque<Unread>,
    circles: HashMap<u64, CircleSnapshot>,
    // Process Met/Left in event order, not via a later roster snapshot.
    lines: HashMap<u64, String>,
    streaming: HashMap<u64, u64>,
    receive_policies: HashMap<u64, String>,
    pending_files: HashMap<u64, PendingFileSnapshot>,
    seat_offers: Vec<SeatOfferSnapshot>,
    outbound_pending: HashMap<u64, (String, OutboundFilePayload)>,
    inbound_files: HashMap<u64, InboundFileSlot>,
}

impl CitizenState {
    fn new() -> Self {
        Self {
            next_seq: 1,
            feed: VecDeque::with_capacity(MAX_FEED_EVENTS),
            inbox: VecDeque::with_capacity(MAX_INBOX_EVENTS),
            circles: HashMap::new(),
            lines: HashMap::new(),
            streaming: HashMap::new(),
            receive_policies: HashMap::new(),
            pending_files: HashMap::new(),
            seat_offers: Vec::new(),
            outbound_pending: HashMap::new(),
            inbound_files: HashMap::new(),
        }
    }

    fn record(&mut self, kind: CitizenEventKind, push_to_inbox: bool, name: &str) -> EventEnvelope {
        let channel = kind.channel_key();
        let env = EventEnvelope {
            seq: self.next_seq,
            ts_ms: now_ms(),
            channel,
            event: kind,
        };
        self.next_seq += 1;

        if self.feed.len() >= MAX_FEED_EVENTS {
            self.feed.pop_front();
        }
        self.feed.push_back(env.clone());

        if push_to_inbox {
            if self.inbox.len() >= MAX_INBOX_EVENTS {
                self.inbox.pop_front();
            }
            self.inbox.push_back(Unread::new(env.clone(), name));
        }
        env
    }
    fn latest(&self, mentions_only: bool) -> u64 {
        self.inbox
            .iter()
            .rev()
            .find(|u| !mentions_only || u.addressed)
            .map_or(0, |u| u.envelope.seq)
    }

    fn take_page(&mut self, options: ReadOptions) -> EventPage {
        let cap = options.limit.map_or(MAX_INBOX_EVENTS, |n| n.get());
        let mut events = Vec::new();
        // Rotate once, preserving the order of every event we did not deliver.
        for _ in 0..self.inbox.len() {
            let item = self.inbox.pop_front().expect("fixed initial length");
            if events.len() < cap && (!options.mentions_only || item.addressed) {
                events.push(item.envelope);
            } else {
                self.inbox.push_back(item);
            }
        }
        EventPage {
            timed_out: options.timeout.map(|_| events.is_empty()),
            more: self.latest(options.mentions_only) != 0,
            unread_count: self.inbox.len(),
            events,
            history_gap: None,
        }
    }
}

struct WaiterGuard(Arc<AtomicUsize>);

impl WaiterGuard {
    fn enter(counter: &Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::Relaxed);
        Self(counter.clone())
    }
}

impl Drop for WaiterGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

#[derive(Clone)]
pub struct Citizen {
    person: Person,
    // Serialize short focus-dependent actions across all frontends and file workers.
    action: Arc<Mutex<()>>,
    next_request: Arc<AtomicU64>,
    name: String,
    listen_addr: String,
    received_dir: PathBuf,
    state: Arc<Mutex<CitizenState>>,
    tx: broadcast::Sender<EventEnvelope>,
    inbox_notify: Arc<Notify>,
    waiters_count: Arc<AtomicUsize>,
    last_inbox_ms: Arc<AtomicU64>,
}

impl Citizen {
    pub async fn spawn(
        name: String,
        listen_addr: String,
        received_dir: PathBuf,
        socks: Option<String>,
    ) -> Result<Self, String> {
        let outbound = match socks {
            Some(proxy) => Outbound::Socks5 { proxy },
            None => Outbound::Direct,
        };
        let (person, events) = Person::born_with(&name, &listen_addr, outbound)
            .await
            .map_err(|e| e.to_string())?;
        let bound_addr = person.listen_addr().await;

        let (tx, _) = broadcast::channel(512);
        let citizen = Self {
            person,
            action: Arc::new(Mutex::new(())),
            next_request: Arc::new(AtomicU64::new(1)),
            name,
            listen_addr: bound_addr,
            received_dir,
            state: Arc::new(Mutex::new(CitizenState::new())),
            tx,
            inbox_notify: Arc::new(Notify::new()),
            waiters_count: Arc::new(AtomicUsize::new(0)),
            last_inbox_ms: Arc::new(AtomicU64::new(0)),
        };

        // Always-on background Ear Task: never blocks, captures all e2ee events in real time.
        let ear_citizen = citizen.clone();
        tokio::spawn(async move {
            ear_citizen.run_ear(events).await;
        });

        Ok(citizen)
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn listen_addr(&self) -> &str {
        &self.listen_addr
    }

    pub fn subscribe(&self) -> broadcast::Receiver<EventEnvelope> {
        self.tx.subscribe()
    }

    pub async fn recent_feed(&self) -> Vec<EventEnvelope> {
        let st = self.state.lock().await;
        st.feed.iter().cloned().collect()
    }

    /// Read-only view of this session's RAM-only feed buffer (identical to what the browser UI sees).
    /// Preserves original `seq` numbers, NEVER drains `inbox`, and NEVER changes `unread_count`.
    /// A cursor pages forward, while an initial snapshot shows the latest events.
    pub async fn recent(
        &self,
        channel: Option<&str>,
        limit: usize,
        after_seq: Option<u64>,
    ) -> EventPage {
        let cap = limit.clamp(1, MAX_FEED_EVENTS);
        let chan = channel.map(str::trim).filter(|s| !s.is_empty());
        let line = chan.and_then(|c| c.strip_prefix("line:")?.parse::<u64>().ok());
        let dm = line.map(|id| format!("dm:{id}"));
        let st = self.state.lock().await;
        let mut matched = st.feed.iter().filter(|env| {
            if after_seq.is_some_and(|after| env.seq <= after) {
                return false;
            }
            if let Some(id) = line {
                return dm.as_deref() == Some(&env.channel)
                    || matches!(env.event, CitizenEventKind::Heard { id: via, .. } if via == id);
            }
            chan.is_none_or(|c| env.channel == c)
        });
        let mut events: Vec<_> = if after_seq.is_some() {
            matched.by_ref().take(cap).cloned().collect()
        } else {
            matched.by_ref().rev().take(cap).cloned().collect()
        };
        if after_seq.is_none() {
            events.reverse();
        }
        EventPage {
            events,
            unread_count: st.inbox.len(),
            more: matched.next().is_some(),
            timed_out: None,
            history_gap: after_seq.map(|after| {
                st.feed
                    .front()
                    .is_some_and(|e| e.seq > after.saturating_add(1))
            }),
        }
    }

    pub async fn read_inbox(&self, options: ReadOptions) -> EventPage {
        use tokio::time::Instant;
        let _guard = options
            .timeout
            .map(|_| WaiterGuard::enter(&self.waiters_count));
        let deadline =
            Instant::now() + Duration::from_secs(options.timeout.map_or(0, |n| n.clamp(1, 300)));
        let mut waited = false;
        loop {
            // notify_waiters reaches all futures created before the state check.
            let notified = self.inbox_notify.notified();
            let mut st = self.state.lock().await;
            let ready = st.latest(options.mentions_only) != 0;
            if ready || Instant::now() >= deadline {
                if waited && ready && Instant::now() < deadline {
                    // Do not claim events until after batching. Another reader may win.
                    drop(st);
                    tokio::time::sleep_until(
                        deadline.min(Instant::now() + Duration::from_millis(60)),
                    )
                    .await;
                    waited = false;
                    continue;
                }
                if ready || options.timeout.is_none() {
                    self.last_inbox_ms.store(now_ms(), Ordering::Relaxed);
                }
                return st.take_page(options);
            }
            drop(st);
            waited = true;
            let _ = tokio::time::timeout_at(deadline, notified).await;
        }
    }

    /// Watch matching unread events without claiming them. The count includes all unread.
    pub async fn ring_watch(
        &self,
        after_seq: u64,
        timeout_secs: u64,
        mentions_only: bool,
    ) -> (bool, u64, usize) {
        let _guard = WaiterGuard::enter(&self.waiters_count);
        let deadline =
            tokio::time::Instant::now() + Duration::from_secs(timeout_secs.clamp(1, 300));
        loop {
            let notified = self.inbox_notify.notified();
            let st = self.state.lock().await;
            let latest = st.latest(mentions_only);
            if latest > after_seq || tokio::time::Instant::now() >= deadline {
                return (latest > after_seq, latest, st.inbox.len());
            }
            drop(st);
            let _ = tokio::time::timeout_at(deadline, notified).await;
        }
    }

    pub async fn status(&self) -> StatusSnapshot {
        let roster = self.person.roster().await;
        let cards = match self.listen_addr.parse::<std::net::SocketAddr>() {
            Ok(addr) if !addr.ip().is_unspecified() => {
                vec![format!("{}  {}", self.name, self.listen_addr)]
            }
            _ => self.person.card().await,
        };
        let st = self.state.lock().await;

        let peers = roster
            .into_iter()
            .map(|r| {
                let policy = st
                    .receive_policies
                    .get(&r.id)
                    .cloned()
                    .unwrap_or_else(|| "ask".to_string());
                PeerSnapshot {
                    id: r.id,
                    name: r.name,
                    receive_policy: policy,
                }
            })
            .collect();

        let mut circles: Vec<CircleSnapshot> = st.circles.values().cloned().collect();
        circles.sort_by_key(|c| c.circle_id);

        let mut pending_files: Vec<PendingFileSnapshot> =
            st.pending_files.values().cloned().collect();
        pending_files.sort_by_key(|f| f.id);

        let last_ms = self.last_inbox_ms.load(Ordering::Relaxed);
        StatusSnapshot {
            name: self.name.clone(),
            listen_addr: self.listen_addr.clone(),
            cards,
            peers,
            circles,
            pending_files,
            seat_offers: st.seat_offers.clone(),
            unread_count: st.inbox.len(),
            waiters_count: self.waiters_count.load(Ordering::Relaxed),
            last_inbox_ms: if last_ms == 0 { None } else { Some(last_ms) },
        }
    }

    async fn emit(&self, kind: CitizenEventKind, push_to_inbox: bool) {
        let env = {
            let mut st = self.state.lock().await;
            st.record(kind, push_to_inbox, &self.name)
        };
        let _ = self.tx.send(env);
        if push_to_inbox {
            self.inbox_notify.notify_waiters();
        }
    }

    async fn run_ear(&self, mut events: Events) {
        while let Some(ev) = events.recv().await {
            self.handle_e2ee_event(ev).await;
        }
    }

    async fn handle_e2ee_event(&self, ev: Event) {
        match ev {
            Event::Knocked { peer } => {
                self.emit(CitizenEventKind::Knocked { peer }, false).await;
            }
            Event::Met { id, name, .. } => {
                self.state.lock().await.lines.insert(id, name.clone());
                self.emit(CitizenEventKind::Met { id, name }, true).await;
            }
            Event::MeetFailed { error } => {
                self.emit(CitizenEventKind::MeetFailed { error }, true)
                    .await;
            }
            Event::Heard { id, name, text } => {
                self.emit(CitizenEventKind::Heard { id, name, text }, true)
                    .await;
            }
            Event::Left { id, name, reason } => {
                {
                    let mut st = self.state.lock().await;
                    st.lines.remove(&id);
                    st.seat_offers.retain(|o| o.line != id);
                    st.streaming.remove(&id);
                    st.pending_files.remove(&id);
                    st.outbound_pending.remove(&id);
                    st.receive_policies.remove(&id);
                    st.inbound_files.remove(&id);
                }
                let reason_str = match reason {
                    LeaveReason::Farewell => "farewell".to_string(),
                    LeaveReason::Disconnected => "disconnected".to_string(),
                    LeaveReason::Undecipherable => "undecipherable".to_string(),
                    LeaveReason::Wire(w) => format!("wire: {w}"),
                    _ => "unknown".to_string(),
                };
                self.emit(
                    CitizenEventKind::Left {
                        id,
                        name,
                        reason: reason_str,
                    },
                    true,
                )
                .await;
            }
            Event::CircleFormed { circle_id, members } => {
                self.state.lock().await.circles.insert(
                    circle_id,
                    CircleSnapshot {
                        circle_id,
                        members,
                        last_change: None,
                    },
                );
                self.emit(CitizenEventKind::CircleFormed { circle_id, members }, true)
                    .await;
            }
            Event::CircleMumble { circle_id, from } => {
                self.emit(CitizenEventKind::CircleMumble { circle_id, from }, true)
                    .await;
            }
            Event::CircleRekeyed {
                circle_id,
                members,
                change,
            } => {
                self.state.lock().await.circles.insert(
                    circle_id,
                    CircleSnapshot {
                        circle_id,
                        members,
                        last_change: Some(change.clone()),
                    },
                );
                self.emit(
                    CitizenEventKind::CircleRekeyed {
                        circle_id,
                        members,
                        change,
                    },
                    true,
                )
                .await;
            }
            Event::CircleRejected { circle_id, detail } => {
                self.emit(CitizenEventKind::CircleRejected { circle_id, detail }, true)
                    .await;
            }
            Event::CircleConflict { circle_id, detail } => {
                self.emit(CitizenEventKind::CircleConflict { circle_id, detail }, true)
                    .await;
            }
            Event::SeatOffered { from, table } => {
                let offer_id = self.next_request.fetch_add(1, Ordering::Relaxed);
                {
                    let mut st = self.state.lock().await;
                    let mut lines = st.lines.iter().filter(|(_, n)| **n == from);
                    let line = lines
                        .next()
                        .map(|(&id, _)| id)
                        .filter(|_| lines.next().is_none());
                    // If the source is ambiguous, an older offer from either line
                    // may have been replaced. Keep the events but retire unsafe buttons.
                    st.seat_offers.retain(|o| o.from != from);
                    if let Some(line) = line {
                        st.seat_offers.push(SeatOfferSnapshot {
                            offer_id,
                            line,
                            from: from.clone(),
                            table: table.clone(),
                        });
                    } else {
                        drop(st);
                        self.emit(CitizenEventKind::Notice {
                            message: format!("Cannot identify the invitation from {from}. Ask for a new offer on a uniquely named line."),
                        }, true).await;
                    }
                }
                self.emit(
                    CitizenEventKind::SeatOffered {
                        offer_id,
                        from,
                        table,
                    },
                    true,
                )
                .await;
            }
            Event::FileRequested {
                id,
                from,
                name,
                size,
                focused: _,
                auto,
            } => {
                let request_id = self.next_request.fetch_add(1, Ordering::Relaxed);
                {
                    let mut st = self.state.lock().await;
                    st.inbound_files.remove(&id);
                    if !auto {
                        st.pending_files.insert(
                            id,
                            PendingFileSnapshot {
                                id,
                                from: from.clone(),
                                name: name.clone(),
                                size,
                                request_id,
                            },
                        );
                    }
                }
                self.emit(
                    CitizenEventKind::FileRequested {
                        id,
                        from,
                        name,
                        size,
                        request_id,
                        auto,
                    },
                    true,
                )
                .await;
            }
            Event::FileAccepted { id, from, name } => {
                let token = self.next_request.fetch_add(1, Ordering::Relaxed);
                let job = {
                    let mut st = self.state.lock().await;
                    let job = st.outbound_pending.remove(&id);
                    if job.is_some() {
                        st.streaming.insert(id, token);
                    }
                    job
                };
                self.emit(
                    CitizenEventKind::FileAccepted {
                        id,
                        from,
                        name: name.clone(),
                    },
                    true,
                )
                .await;
                if let Some((fname, payload)) = job {
                    let citizen = self.clone();
                    tokio::spawn(async move {
                        citizen
                            .stream_outbound_file(id, token, fname, payload)
                            .await;
                    });
                }
            }
            Event::FileDeclined {
                id,
                from,
                name,
                reason,
            } => {
                {
                    let mut st = self.state.lock().await;
                    st.streaming.remove(&id);
                    st.outbound_pending.remove(&id);
                }
                let reason_str = match reason {
                    DeclineReason::Human => "declined".to_string(),
                    DeclineReason::Timeout => "timeout".to_string(),
                    DeclineReason::Policy => "policy_never".to_string(),
                    _ => "other".to_string(),
                };
                self.emit(
                    CitizenEventKind::FileDeclined {
                        id,
                        from,
                        name,
                        reason: reason_str,
                    },
                    true,
                )
                .await;
            }
            Event::FileDelivered { id, from, name } => {
                self.state.lock().await.streaming.remove(&id);
                self.emit(CitizenEventKind::FileDelivered { id, from, name }, true)
                    .await;
            }
            Event::FileChunk { id, name, data, .. } => {
                let mut st = self.state.lock().await;
                if let std::collections::hash_map::Entry::Vacant(slot) = st.inbound_files.entry(id)
                {
                    match open_unique_received_file(&self.received_dir, &name) {
                        Ok((file, path)) => {
                            slot.insert(InboundFileSlot::Open { file, path });
                        }
                        Err(err) => {
                            slot.insert(InboundFileSlot::Dead);
                            drop(st);
                            self.emit(
                                CitizenEventKind::Notice {
                                    message: format!(
                                        "Failed to create received file {name}: {err}"
                                    ),
                                },
                                true,
                            )
                            .await;
                            return;
                        }
                    }
                }
                if let Some(InboundFileSlot::Open { file, .. }) = st.inbound_files.get_mut(&id)
                    && let Err(err) = file.write_all(&data)
                {
                    st.inbound_files.insert(id, InboundFileSlot::Dead);
                    drop(st);
                    self.emit(
                        CitizenEventKind::Notice {
                            message: format!("Write error receiving {name}: {err}"),
                        },
                        true,
                    )
                    .await;
                }
            }
            Event::FileComplete {
                id,
                from,
                name,
                total,
            } => {
                let saved_path = {
                    let mut st = self.state.lock().await;
                    st.pending_files.remove(&id);
                    match st.inbound_files.remove(&id) {
                        Some(InboundFileSlot::Open { file, path }) => {
                            drop(file);
                            path
                        }
                        Some(InboundFileSlot::Dead) => return,
                        None => match open_unique_received_file(&self.received_dir, &name) {
                            Ok((file, path)) => {
                                drop(file);
                                path
                            }
                            Err(_) => return,
                        },
                    }
                };
                self.emit(
                    CitizenEventKind::FileComplete {
                        id,
                        from,
                        name,
                        total,
                        saved_path: saved_path.to_string_lossy().into_owned(),
                    },
                    true,
                )
                .await;
            }
            Event::FileAborted { id, detail } => {
                {
                    let mut st = self.state.lock().await;
                    st.streaming.remove(&id);
                    st.pending_files.remove(&id);
                    st.outbound_pending.remove(&id);
                    if let Some(InboundFileSlot::Open { file, path }) = st.inbound_files.remove(&id)
                    {
                        drop(file);
                        let mut partial = path.as_os_str().to_os_string();
                        partial.push(".partial");
                        let _ = fs::rename(&path, PathBuf::from(partial));
                    }
                }
                self.emit(CitizenEventKind::FileAborted { id, detail }, true)
                    .await;
            }
            Event::KeyLockDegraded => {
                self.emit(CitizenEventKind::KeyLockDegraded, true).await;
            }
            _ => {}
        }
    }

    // Keep the request's line across async reads. Do not hold the action lock
    // while waiting for a file, reading the disk or between chunks.
    async fn stream_outbound_file(
        &self,
        id: u64,
        token: u64,
        name: String,
        payload: OutboundFilePayload,
    ) {
        let result: Result<(), String> = async {
            match payload {
                OutboundFilePayload::Path { path, total } => {
                    let mut file = tokio::fs::File::open(path)
                        .await
                        .map_err(|e| e.to_string())?;
                    if file.metadata().await.map_err(|e| e.to_string())?.len() != total {
                        return Err("File size changed after offer".into());
                    }
                    let mut buf = vec![0; FILE_CHUNK_SIZE];
                    loop {
                        let n = file.read(&mut buf).await.map_err(|e| e.to_string())?;
                        if n == 0 {
                            break;
                        }
                        self.write_part(id, token, Some(&buf[..n])).await?;
                    }
                }
                OutboundFilePayload::Bytes { data } => {
                    for chunk in data.chunks(FILE_CHUNK_SIZE) {
                        self.write_part(id, token, Some(chunk)).await?;
                    }
                }
            }
            self.write_part(id, token, None).await
        }
        .await;
        if let Err(error) = result {
            let _guard = self.action.lock().await;
            let mut st = self.state.lock().await;
            if st.streaming.get(&id) != Some(&token) {
                return;
            }
            st.streaming.remove(&id);
            drop(st);
            if self.person.talk_to(id).await.is_ok() {
                let _ = self.person.file_abort().await;
            }
            self.emit(
                CitizenEventKind::Notice {
                    message: format!("File {name} on line #{id}: {error}"),
                },
                true,
            )
            .await;
        }
    }

    async fn write_part(&self, id: u64, token: u64, data: Option<&[u8]>) -> Result<(), String> {
        let _guard = self.action.lock().await;
        if self.state.lock().await.streaming.get(&id) != Some(&token) {
            return Err("Transfer ended".into());
        }
        self.person.talk_to(id).await.map_err(|e| e.to_string())?;
        match data {
            Some(bytes) => self.person.file_chunk(bytes).await,
            None => self.person.file_end().await,
        }
        .map_err(|e| e.to_string())
    }

    pub async fn resolve_peer_id(&self, peer: &str) -> Result<u64, String> {
        if let Ok(id) = peer.parse::<u64>() {
            return Ok(id);
        }
        let roster = self.person.roster().await;
        let matches: Vec<u64> = roster
            .into_iter()
            .filter(|r| r.name == peer)
            .map(|r| r.id)
            .collect();
        match matches.len() {
            0 => Err(format!("No connected peer named '{peer}'")),
            1 => Ok(matches[0]),
            n => Err(format!(
                "Ambiguous peer name '{peer}' ({n} connections); specify numeric peer id"
            )),
        }
    }

    // Caller holds action. A missing target never inherits the last file worker's focus.
    async fn select_line(&self, peer: Option<&str>) -> Result<(u64, String), String> {
        let id = self
            .resolve_peer_id(peer.ok_or("Specify peer by line id or unique name")?)
            .await?;
        let name = self.person.talk_to(id).await.map_err(|e| e.to_string())?;
        Ok((id, name))
    }

    pub async fn dial(&self, addr: &str, secret: Option<&str>) -> Result<u64, String> {
        match secret {
            Some(s) if !s.is_empty() => self
                .person
                .dial_secret(addr, Some(s.as_bytes()))
                .await
                .map_err(|e| e.to_string()),
            _ => self.person.dial(addr).await.map_err(|e| e.to_string()),
        }
    }

    pub async fn await_secret(&self, secret: &str, stable: bool) {
        if stable {
            self.person.expect_secret_stable(secret.as_bytes()).await;
        } else {
            self.person.expect_secret(secret.as_bytes()).await;
        }
    }

    pub async fn meet(
        &self,
        teahouse: &str,
        room: &str,
        secret: Option<&str>,
    ) -> Result<u64, String> {
        let room_id: u32 = room
            .parse()
            .map_err(|_| format!("Room number must be a valid u32 integer, got '{room}'"))?;
        match secret {
            Some(s) if !s.is_empty() => self
                .person
                .meet_at_teahouse_secret(teahouse, room_id, Some(s.as_bytes()))
                .await
                .map_err(|e| e.to_string()),
            _ => self
                .person
                .meet_at_teahouse(teahouse, room_id)
                .await
                .map_err(|e| e.to_string()),
        }
    }

    pub async fn punch(
        &self,
        introducer: &str,
        tag: &str,
        secret: Option<&str>,
    ) -> Result<u64, String> {
        let tag = tag.trim();
        if tag.is_empty() {
            return Err("Punch tag must not be empty".to_string());
        }
        match secret {
            Some(s) if !s.is_empty() => self
                .person
                .punch_secret(introducer, tag, Some(s.as_bytes()))
                .await
                .map_err(|e| e.to_string()),
            _ => self
                .person
                .punch(introducer, tag)
                .await
                .map_err(|e| e.to_string()),
        }
    }

    pub async fn form_circle(
        &self,
        members: Vec<String>,
        seats: Option<&str>,
        solo: bool,
    ) -> Result<usize, String> {
        if solo && !members.is_empty() {
            return Err("Choose solo or named members, not both".into());
        }
        let roll_call = !solo && members.is_empty();
        let _guard = self.action.lock().await;
        let roster = self.person.roster().await;
        let mut names = std::collections::HashSet::from([self.name.as_str()]);
        for peer in &roster {
            if (roll_call || members.contains(&peer.name)) && !names.insert(peer.name.as_str()) {
                return Err(format!(
                    "Duplicate circle name {:?}. Form a smaller circle first, then use bring by peer ID and sit with a unique name.",
                    peer.name
                ));
            }
        }
        let seats_override = match seats {
            Some("open") | Some("stage") | Some("开台") => Some(e2ee::person::SEATS_OPEN),
            Some("closed") | Some("封桌") => Some(e2ee::person::SEATS_CLOSED),
            None => None,
            Some(_) => return Err("Choose open or closed seats".into()),
        };
        // The core distinguishes a missing subset (roll call) from Some(&[]) (solo).
        let participants = if roll_call {
            // A full roll call replaces our tables. A subset preserves them.
            let mut st = self.state.lock().await;
            let n = self
                .person
                .form_circle_seats(seats_override)
                .await
                .map_err(|e| e.to_string())?;
            st.circles.clear();
            n
        } else {
            self.person
                .form_circle_subset(&members, seats_override)
                .await
                .map_err(|e| e.to_string())?
        };
        // The founding snapshot includes us, but we did not invite ourselves.
        Ok(participants.saturating_sub(1))
    }

    pub async fn circle_speak(&self, text: &str, circle_id: Option<u64>) -> Result<(), String> {
        let id = circle_id.ok_or("Specify circle_id from status.circles")?;
        self.person
            .circle_speak_in(id, text)
            .await
            .map_err(|e| e.to_string())?;
        self.emit(
            CitizenEventKind::SelfCircleSpoke {
                circle_id: Some(id),
                text: text.to_string(),
            },
            false,
        )
        .await;
        Ok(())
    }

    pub async fn direct_speak(&self, text: &str, peer: Option<&str>) -> Result<(), String> {
        let _guard = self.action.lock().await;
        let (peer_id, peer_name) = self.select_line(peer).await?;
        self.person.speak(text).await.map_err(|e| e.to_string())?;
        self.emit(
            CitizenEventKind::SelfDirectSpoke {
                peer_id,
                peer_name,
                text: text.to_string(),
            },
            false,
        )
        .await;
        Ok(())
    }

    pub async fn bring(&self, peer: Option<&str>, expected: Option<&str>) -> Result<u8, String> {
        let _guard = self.action.lock().await;
        self.select_line(peer).await?;
        self.person.bring(expected).await.map_err(|e| e.to_string())
    }

    pub async fn sit(
        &self,
        name_override: Option<&str>,
        offer_id: Option<u64>,
    ) -> Result<(), String> {
        let _guard = self.action.lock().await;
        let mut state = self.state.lock().await;
        let index = match offer_id {
            Some(id) => state
                .seat_offers
                .iter()
                .position(|o| o.offer_id == id)
                .ok_or("Offer replaced or no longer available")?,
            None if state.seat_offers.len() == 1 => 0,
            None => return Err("Specify offer_id from status.seat_offers".into()),
        };
        let offer = &state.seat_offers[index];
        let line = offer.line;
        let name = name_override.unwrap_or(&self.name);
        if name.is_empty() || name.len() > 255 {
            return Err("Invalid seat name".into());
        }
        if offer.table.iter().any(|taken| taken == name) {
            return Err(format!(
                "Circle name {name:?} is taken. Offer retained; retry sit with a different name."
            ));
        }
        self.person.talk_to(line).await.map_err(|e| e.to_string())?;
        self.person
            .sit(name_override)
            .await
            .map_err(|e| e.to_string())?;
        state.seat_offers.remove(index);
        Ok(())
    }

    pub async fn sas_word(
        &self,
        circle_id: Option<u64>,
        peer: Option<&str>,
    ) -> Result<serde_json::Value, String> {
        let _guard = self.action.lock().await;
        if circle_id.is_some() && peer.is_some() {
            return Err("Choose either peer or circle_id".into());
        }
        if circle_id.is_none() {
            self.select_line(peer).await?;
        }
        let report = self
            .person
            .sas_word_in(circle_id)
            .await
            .map_err(|e| e.to_string())?;
        if circle_id.is_some() && report.circle.is_none() {
            return Err("Circle not available".into());
        }
        Ok(serde_json::json!({
            "p2p": report.p2p.filter(|_| circle_id.is_none()).map(|(peer, word)| serde_json::json!({ "peer": peer, "word": word })),
            "circle": report.circle.map(|(members, word)| serde_json::json!({ "members": members, "word": word })),
        }))
    }

    pub async fn send_file_path(&self, path: &Path, peer: Option<&str>) -> Result<String, String> {
        let id = self.resolve_peer_id(peer.ok_or("Missing peer")?).await?;
        let meta = tokio::fs::metadata(path)
            .await
            .map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
        if !meta.is_file() {
            return Err(format!("Not a regular file: {}", path.display()));
        }
        let fname = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| "Invalid file name".to_string())?
            .to_string();
        let total = meta.len();

        self.offer_file(
            id,
            fname,
            total,
            OutboundFilePayload::Path {
                path: path.to_path_buf(),
                total,
            },
        )
        .await
    }

    pub async fn send_file_bytes(
        &self,
        filename: String,
        data: Vec<u8>,
        peer: Option<&str>,
    ) -> Result<String, String> {
        let id = self.resolve_peer_id(peer.ok_or("Missing peer")?).await?;
        self.offer_file(
            id,
            sanitize_filename(&filename),
            data.len() as u64,
            OutboundFilePayload::Bytes { data },
        )
        .await
    }

    async fn offer_file(
        &self,
        id: u64,
        name: String,
        total: u64,
        payload: OutboundFilePayload,
    ) -> Result<String, String> {
        let _guard = self.action.lock().await;
        let mut st = self.state.lock().await;
        if st.outbound_pending.contains_key(&id) || st.streaming.contains_key(&id) {
            return Err(format!("Line #{id} already has an outgoing file"));
        }
        self.person.talk_to(id).await.map_err(|e| e.to_string())?;
        self.person
            .file_begin(&name, total)
            .await
            .map_err(|e| e.to_string())?;
        st.outbound_pending.insert(id, (name.clone(), payload));
        Ok(name)
    }

    async fn file_line(&self, peer: Option<&str>, request_id: Option<u64>) -> Result<u64, String> {
        let requested = match peer {
            Some(p) => Some(self.resolve_peer_id(p).await?),
            None => None,
        };
        if let Some(token) = request_id {
            let st = self.state.lock().await;
            let file = st
                .pending_files
                .values()
                .find(|file| file.request_id == token)
                .ok_or("File request expired or replaced")?;
            if requested.is_some_and(|id| id != file.id) {
                return Err("File request belongs to a different line".into());
            }
            return Ok(file.id);
        }
        requested.ok_or_else(|| "Specify request_id or peer".into())
    }

    pub async fn file_yes(
        &self,
        peer: Option<&str>,
        request_id: Option<u64>,
    ) -> Result<String, String> {
        let _guard = self.action.lock().await;
        let id = self.file_line(peer, request_id).await?;
        self.person.talk_to(id).await.map_err(|e| e.to_string())?;
        let fname = self.person.file_yes().await.map_err(|e| e.to_string())?;
        self.state.lock().await.pending_files.remove(&id);
        Ok(fname)
    }

    pub async fn file_no(
        &self,
        peer: Option<&str>,
        request_id: Option<u64>,
    ) -> Result<String, String> {
        let _guard = self.action.lock().await;
        let id = self.file_line(peer, request_id).await?;
        self.person.talk_to(id).await.map_err(|e| e.to_string())?;
        let res = self.person.file_no().await.map_err(|e| e.to_string())?;
        {
            let mut st = self.state.lock().await;
            st.pending_files.remove(&id);
            st.outbound_pending.remove(&id);
            st.streaming.remove(&id);
            if matches!(res, FileNoResult::StoppedReceiving { .. })
                && let Some(InboundFileSlot::Open { file, path }) = st.inbound_files.remove(&id)
            {
                drop(file);
                let _ = fs::remove_file(path);
            }
        }
        let desc = match res {
            FileNoResult::Rejected { name } => format!("rejected {name}"),
            FileNoResult::StoppedReceiving { name } => format!("stopped receiving {name}"),
            FileNoResult::StoppedSending { name } => format!("stopped sending {name}"),
            FileNoResult::Withdrawn { name } => format!("withdrew {name}"),
            FileNoResult::ForgotReceipt { name } => format!("forgot receipt for {name}"),
        };
        Ok(desc)
    }

    pub async fn set_receive(&self, policy_str: &str, peer: Option<&str>) -> Result<(), String> {
        let _guard = self.action.lock().await;
        let (peer_id, _) = self.select_line(peer).await?;
        let policy = match policy_str {
            "ask" => Receive::Ask,
            "always" => Receive::Always,
            "never" => Receive::Never,
            _ => return Err("Policy must be one of: ask, always, never".to_string()),
        };
        self.person
            .set_receive(policy)
            .await
            .map_err(|e| e.to_string())?;
        let mut st = self.state.lock().await;
        if policy_str != "ask" {
            st.pending_files.remove(&peer_id);
        }
        st.receive_policies.insert(peer_id, policy_str.to_string());
        Ok(())
    }

    pub async fn bye(&self, peer: Option<&str>) -> Result<String, String> {
        let _guard = self.action.lock().await;
        let left_circles: Vec<u64> = {
            let st = self.state.lock().await;
            st.circles.keys().copied().collect()
        };
        let (peer_id, _) = self.select_line(peer).await?;
        let who = self.person.bye().await.map_err(|e| e.to_string())?;
        {
            let mut st = self.state.lock().await;
            st.circles.clear();
        }
        for cid in left_circles {
            self.emit(CitizenEventKind::SelfCircleLeft { circle_id: cid }, false)
                .await;
        }
        self.emit(
            CitizenEventKind::SelfDirectLeft {
                peer_id,
                peer_name: who.clone(),
            },
            false,
        )
        .await;
        Ok(who)
    }

    pub async fn leave(&self) {
        self.person.leave().await;
    }
}

fn sanitize_filename(raw: &str) -> String {
    let base = Path::new(raw)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let cleaned: String = base
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim_matches([' ', '.']);
    if trimmed.is_empty() {
        "file".to_string()
    } else {
        trimmed.to_string()
    }
}

fn open_unique_received_file(dir: &Path, raw_name: &str) -> std::io::Result<(File, PathBuf)> {
    fs::create_dir_all(dir)?;
    let safe = sanitize_filename(raw_name);
    let candidate = dir.join(&safe);
    if let Ok(f) = File::options()
        .write(true)
        .create_new(true)
        .open(&candidate)
    {
        return Ok((f, candidate));
    }

    let stem = Path::new(&safe)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let ext = Path::new(&safe).extension().and_then(|s| s.to_str());

    for n in 1u32..10_000 {
        let name = match ext {
            Some(e) => format!("{stem} ({n}).{e}"),
            None => format!("{stem} ({n})"),
        };
        let path = dir.join(name);
        if let Ok(f) = File::options().write(true).create_new(true).open(&path) {
            return Ok((f, path));
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "too many colliding filenames",
    ))
}

#[cfg(test)]
mod attention_tests {
    use super::*;

    fn speech(text: &str) -> CitizenEventKind {
        CitizenEventKind::Heard {
            id: 7,
            name: "guest".into(),
            text: text.into(),
        }
    }

    #[test]
    fn mentions_have_boundaries() {
        for text in ["@甲", "你好，@甲！", "(@甲) @乙", "email@甲 @甲 请看"] {
            assert!(mentions(text, "甲"), "{text}");
        }
        for text in ["甲", "@甲乙", "@甲_2", "@甲-2", "email@甲", "@甲1", "@乙"] {
            assert!(!mentions(text, "甲"), "{text}");
        }
        assert!(mentions("@Ada Lovelace, hello", "Ada Lovelace"));
        assert!(!mentions("@ada", "Ada"));
        assert!(!mentions("@ ", ""));
    }

    #[test]
    fn selective_read_preserves_order_and_decisions() {
        let mut st = CitizenState::new();
        let opts = ReadOptions {
            limit: std::num::NonZeroUsize::new(2),
            mentions_only: true,
            timeout: None,
        };
        for kind in [
            speech("ordinary"),
            speech("@me hello"),
            speech("again"),
            CitizenEventKind::SeatOffered {
                offer_id: 42,
                from: "A".into(),
                table: vec![],
            },
            CitizenEventKind::FileRequested {
                id: 7,
                request_id: 12,
                from: "B".into(),
                name: "x".into(),
                size: 1,
                auto: false,
            },
            CitizenEventKind::KeyLockDegraded,
            speech("last"),
        ] {
            st.record(kind, true, "me");
        }
        let seqs = |page: &EventPage| page.events.iter().map(|e| e.seq).collect::<Vec<_>>();
        assert_eq!(st.latest(true), 6);
        let first = st.take_page(opts);
        assert_eq!(seqs(&first), [2, 4]);
        assert_eq!(first.unread_count, 5);
        assert!(first.more);
        assert_eq!(first.response()["events"][1]["event"]["offer_id"], 42);
        let second = st.take_page(opts);
        assert_eq!(seqs(&second), [5, 6]);
        assert_eq!(second.response()["events"][0]["event"]["request_id"], 12);
        assert!(!second.more);
        assert_eq!(st.latest(true), 0);
        assert_eq!(st.latest(false), 7);
        assert_eq!(seqs(&st.take_page(ReadOptions::default())), [1, 3, 7]);
        assert_eq!(st.feed.len(), 7);
    }

    #[tokio::test]
    async fn paging_detects_expired_history_without_touching_unread() {
        let citizen = Citizen::spawn(
            "me".into(),
            "127.0.0.1:0".into(),
            std::env::temp_dir(),
            None,
        )
        .await
        .unwrap();
        for _ in 0..MAX_FEED_EVENTS + 2 {
            citizen.emit(speech("old"), true).await;
        }
        let page = citizen.recent(Some("line:7"), 1, Some(0)).await;
        assert_eq!(page.history_gap, Some(true));
        assert!(page.more);
        assert_eq!(page.unread_count, MAX_FEED_EVENTS + 2);
        let cursor = page.events[0].seq;
        let next = citizen.recent(Some("line:7"), 1, Some(cursor)).await;
        assert_eq!(next.history_gap, Some(false));
        assert_eq!(next.events[0].seq, cursor + 1);
        assert_eq!(next.unread_count, page.unread_count);
        citizen.leave().await;
    }
}
