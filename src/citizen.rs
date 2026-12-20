use std::collections::{HashMap, VecDeque};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use e2ee::{
    CircleOrigin, DeclineReason, Event, Events, FileNoResult, LeaveReason, Outbound, Person,
    Receive,
};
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
            Some(Flex::Str(s)) => s.trim().parse::<u64>().map(Some).map_err(serde::de::Error::custom),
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
    pub focused: bool,
    pub receive_policy: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CircleSnapshot {
    #[serde(with = "u64_str")]
    pub circle_id: u64,
    pub members: usize,
    pub origin: String,
    pub origin_by: Option<String>,
    pub roster: Vec<String>,
    pub last_change: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingFileSnapshot {
    pub id: u64,
    pub from: String,
    pub name: String,
    pub size: u64,
    pub focused: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingCallSnapshot {
    pub id: u64,
    pub from: String,
    pub peer: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeatOfferSnapshot {
    pub from: String,
    pub table: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusSnapshot {
    pub name: String,
    pub listen_addr: String,
    pub cards: Vec<String>,
    pub call_receive_policy: String,
    pub peers: Vec<PeerSnapshot>,
    pub circles: Vec<CircleSnapshot>,
    #[serde(default, with = "opt_u64_str")]
    pub active_circle: Option<u64>,
    pub pending_calls: Vec<PendingCallSnapshot>,
    pub pending_files: Vec<PendingFileSnapshot>,
    pub seat_offer: Option<SeatOfferSnapshot>,
    pub unread_count: usize,
    pub waiters_count: usize,
    pub last_inbox_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CitizenEventKind {
    SelfDirectSpoke { peer_id: u64, peer_name: String, text: String },
    SelfDirectLeft { peer_id: u64, peer_name: String },
    SelfCircleSpoke {
        #[serde(default, with = "opt_u64_str")]
        circle_id: Option<u64>,
        text: String,
    },
    SelfCircleLeft {
        #[serde(with = "u64_str")]
        circle_id: u64,
    },
    Knocked { peer: String },
    CallRequested { id: u64, from: String, peer: String },
    CallDeclined { from: String, reason: String },
    CallAborted { id: u64, detail: String },
    Met { id: u64, name: String, focused: bool },
    MeetFailed { error: String },
    Heard { id: u64, name: String, text: String },
    CircleHeard {
        #[serde(with = "u64_str")]
        circle_id: u64,
        via_peer_id: u64,
        name: String,
        text: String,
    },
    Left { id: u64, name: String, reason: String },
    FocusReturned { to: Option<u64> },
    CircleFormed {
        #[serde(with = "u64_str")]
        circle_id: u64,
        members: usize,
        origin: String,
        origin_by: Option<String>,
        roster: Vec<String>,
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
        roster: Vec<String>,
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
    SeatOffered { from: String, table: Vec<String> },
    FileRequested { id: u64, from: String, name: String, size: u64, focused: bool, auto: bool },
    FileAccepted { id: u64, from: String, name: String },
    FileDeclined { id: u64, from: String, name: String, reason: String },
    FileDelivered { id: u64, from: String, name: String },
    FileComplete { id: u64, from: String, name: String, total: u64, saved_path: String },
    FileAborted { id: u64, detail: String },
    KeyLockDegraded,
    Notice { message: String },
}

impl CitizenEventKind {
    pub fn channel_key(&self) -> String {
        match self {
            CitizenEventKind::SelfDirectSpoke { peer_id, .. }
            | CitizenEventKind::SelfDirectLeft { peer_id, .. } => format!("dm:{peer_id}"),
            CitizenEventKind::Heard { id, .. }
            | CitizenEventKind::Met { id, .. }
            | CitizenEventKind::Left { id, .. }
            | CitizenEventKind::FileRequested { id, .. }
            | CitizenEventKind::FileAccepted { id, .. }
            | CitizenEventKind::FileDeclined { id, .. }
            | CitizenEventKind::FileDelivered { id, .. }
            | CitizenEventKind::FileComplete { id, .. }
            | CitizenEventKind::FileAborted { id, .. } => format!("dm:{id}"),
            CitizenEventKind::SelfCircleSpoke { circle_id: Some(cid), .. } => {
                format!("circle:{cid}")
            }
            CitizenEventKind::SelfCircleLeft { circle_id }
            | CitizenEventKind::CircleHeard { circle_id, .. }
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

struct CitizenState {
    next_seq: u64,
    feed: VecDeque<EventEnvelope>,
    inbox: VecDeque<EventEnvelope>,
    circles: HashMap<u64, CircleSnapshot>,
    active_circle: Option<u64>,
    receive_policies: HashMap<u64, String>,
    pending_files: HashMap<u64, PendingFileSnapshot>,
    seat_offer: Option<SeatOfferSnapshot>,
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
            active_circle: None,
            receive_policies: HashMap::new(),
            pending_files: HashMap::new(),
            seat_offer: None,
            outbound_pending: HashMap::new(),
            inbound_files: HashMap::new(),
        }
    }

    fn record(&mut self, kind: CitizenEventKind, push_to_inbox: bool) -> EventEnvelope {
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
            self.inbox.push_back(env.clone());
        }
        env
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

fn receive_to_str(r: Receive) -> &'static str {
    match r {
        Receive::Ask => "ask",
        Receive::Always => "always",
        Receive::Never => "never",
    }
}

#[derive(Clone)]
pub struct Citizen {
    person: Person,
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
    /// Returns `(matching_events, current_unread_count)`.
    pub async fn recent(
        &self,
        channel: Option<&str>,
        limit: usize,
        after_seq: Option<u64>,
    ) -> (Vec<EventEnvelope>, usize) {
        let cap = limit.clamp(1, MAX_FEED_EVENTS);
        let chan = channel.map(|s| s.trim()).filter(|s| !s.is_empty());
        let st = self.state.lock().await;
        let mut matched: Vec<EventEnvelope> = st
            .feed
            .iter()
            .filter(|env| {
                if let Some(c) = chan {
                    if env.channel != c {
                        return false;
                    }
                }
                if let Some(after) = after_seq {
                    if env.seq <= after {
                        return false;
                    }
                }
                true
            })
            .cloned()
            .collect();
        if matched.len() > cap {
            let drop_n = matched.len() - cap;
            matched.drain(..drop_n);
        }
        (matched, st.inbox.len())
    }

    pub async fn drain_inbox(&self) -> Vec<EventEnvelope> {
        self.last_inbox_ms.store(now_ms(), Ordering::Relaxed);
        let mut st = self.state.lock().await;
        st.inbox.drain(..).collect()
    }

    pub async fn wait_inbox(&self, timeout_secs: u64) -> (Vec<EventEnvelope>, bool) {
        let _guard = WaiterGuard::enter(&self.waiters_count);
        {
            let mut st = self.state.lock().await;
            if !st.inbox.is_empty() {
                self.last_inbox_ms.store(now_ms(), Ordering::Relaxed);
                return (st.inbox.drain(..).collect(), false);
            }
        }

        let notified = self.inbox_notify.notified();
        tokio::pin!(notified);
        // Re-check after registering waiter to avoid lost wakeups.
        {
            let mut st = self.state.lock().await;
            if !st.inbox.is_empty() {
                self.last_inbox_ms.store(now_ms(), Ordering::Relaxed);
                return (st.inbox.drain(..).collect(), false);
            }
        }

        let timeout = Duration::from_secs(timeout_secs.clamp(1, 300));
        match tokio::time::timeout(timeout, notified).await {
            Ok(()) => {
                // Brief coalesce window (60ms) so rapid bursts arrive together cleanly.
                tokio::time::sleep(Duration::from_millis(60)).await;
                self.last_inbox_ms.store(now_ms(), Ordering::Relaxed);
                let mut st = self.state.lock().await;
                (st.inbox.drain(..).collect(), false)
            }
            Err(_) => {
                let mut st = self.state.lock().await;
                let drained: Vec<EventEnvelope> = st.inbox.drain(..).collect();
                let timed_out = drained.is_empty();
                if !timed_out {
                    self.last_inbox_ms.store(now_ms(), Ordering::Relaxed);
                }
                (drained, timed_out)
            }
        }
    }

    /// Read-only telephone ringer watch: NEVER drains or mutates the inbox.
    /// Returns (rang, latest_seq, unread_count).
    pub async fn ring_watch(&self, after_seq: u64, timeout_secs: u64) -> (bool, u64, usize) {
        let _guard = WaiterGuard::enter(&self.waiters_count);
        let check = |st: &CitizenState| -> (bool, u64, usize) {
            let latest = st.inbox.back().map(|e| e.seq).unwrap_or(0);
            let unread = st.inbox.len();
            (latest > after_seq && unread > 0, latest, unread)
        };

        {
            let st = self.state.lock().await;
            let res = check(&st);
            if res.0 {
                return res;
            }
        }

        let notified = self.inbox_notify.notified();
        tokio::pin!(notified);
        {
            let st = self.state.lock().await;
            let res = check(&st);
            if res.0 {
                return res;
            }
        }

        let timeout = Duration::from_secs(timeout_secs.clamp(1, 300));
        let _ = tokio::time::timeout(timeout, notified).await;
        let st = self.state.lock().await;
        check(&st)
    }

    pub async fn status(&self) -> StatusSnapshot {
        let roster = self.person.roster().await;
        let cards = match self.listen_addr.parse::<std::net::SocketAddr>() {
            Ok(addr) if !addr.ip().is_unspecified() => {
                vec![format!("{}  {}", self.name, self.listen_addr)]
            }
            _ => self.person.card().await,
        };
        let call_policy = self.person.call_receive().await;
        let pending_calls = self
            .person
            .pending_calls()
            .await
            .into_iter()
            .map(|c| PendingCallSnapshot {
                id: c.id,
                from: c.from,
                peer: c.peer,
            })
            .collect();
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
                    focused: r.focused,
                    receive_policy: policy,
                }
            })
            .collect();

        let mut circles: Vec<CircleSnapshot> = st.circles.values().cloned().collect();
        circles.sort_by_key(|c| c.circle_id);

        let mut pending_files: Vec<PendingFileSnapshot> = st.pending_files.values().cloned().collect();
        pending_files.sort_by_key(|f| f.id);

        let last_ms = self.last_inbox_ms.load(Ordering::Relaxed);
        StatusSnapshot {
            name: self.name.clone(),
            listen_addr: self.listen_addr.clone(),
            cards,
            call_receive_policy: receive_to_str(call_policy).to_string(),
            peers,
            circles,
            active_circle: st.active_circle,
            pending_calls,
            pending_files,
            seat_offer: st.seat_offer.clone(),
            unread_count: st.inbox.len(),
            waiters_count: self.waiters_count.load(Ordering::Relaxed),
            last_inbox_ms: if last_ms == 0 { None } else { Some(last_ms) },
        }
    }

    async fn emit(&self, kind: CitizenEventKind, push_to_inbox: bool) {
        let env = {
            let mut st = self.state.lock().await;
            st.record(kind, push_to_inbox)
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
            Event::CallRequested { id, from, peer } => {
                self.emit(CitizenEventKind::CallRequested { id, from, peer }, true)
                    .await;
            }
            Event::CallDeclined { from, reason } => {
                let reason_str = match reason {
                    DeclineReason::Human => "declined".to_string(),
                    DeclineReason::Timeout => "timeout".to_string(),
                    DeclineReason::Policy => "policy_never".to_string(),
                    _ => "other".to_string(),
                };
                self.emit(
                    CitizenEventKind::CallDeclined {
                        from,
                        reason: reason_str,
                    },
                    true,
                )
                .await;
            }
            Event::CallAborted { id, detail } => {
                self.emit(CitizenEventKind::CallAborted { id, detail }, true)
                    .await;
            }
            Event::Met { id, name, focused } => {
                self.emit(CitizenEventKind::Met { id, name, focused }, true).await;
            }
            Event::MeetFailed { error } => {
                self.emit(CitizenEventKind::MeetFailed { error }, true).await;
            }
            Event::Heard { id, name, text } => {
                self.emit(CitizenEventKind::Heard { id, name, text }, true).await;
            }
            Event::CircleHeard {
                circle_id,
                id,
                name,
                text,
            } => {
                self.emit(
                    CitizenEventKind::CircleHeard {
                        circle_id,
                        via_peer_id: id,
                        name,
                        text,
                    },
                    true,
                )
                .await;
            }
            Event::Left { id, name, reason } => {
                {
                    let mut st = self.state.lock().await;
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
            Event::FocusReturned { to } => {
                self.emit(CitizenEventKind::FocusReturned { to }, false).await;
            }
            Event::CircleFormed {
                circle_id,
                members,
                origin,
                roster,
            } => {
                let (origin_kind, origin_by) = match origin {
                    CircleOrigin::CreatedByMe => ("created_by_me".to_string(), None),
                    CircleOrigin::CreatedBy(who) => ("created_by".to_string(), Some(who)),
                    CircleOrigin::InvitedBy(who) => ("invited_by".to_string(), Some(who)),
                };
                {
                    let mut st = self.state.lock().await;
                    st.circles.insert(
                        circle_id,
                        CircleSnapshot {
                            circle_id,
                            members,
                            origin: origin_kind.clone(),
                            origin_by: origin_by.clone(),
                            roster: roster.clone(),
                            last_change: None,
                        },
                    );
                    st.active_circle = Some(circle_id);
                    st.seat_offer = None;
                }
                self.emit(
                    CitizenEventKind::CircleFormed {
                        circle_id,
                        members,
                        origin: origin_kind,
                        origin_by,
                        roster,
                    },
                    true,
                )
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
                roster,
            } => {
                {
                    let mut st = self.state.lock().await;
                    let (prev_origin, prev_by) = st
                        .circles
                        .get(&circle_id)
                        .map(|c| (c.origin.clone(), c.origin_by.clone()))
                        .unwrap_or_else(|| ("created_by_me".to_string(), None));
                    st.circles.insert(
                        circle_id,
                        CircleSnapshot {
                            circle_id,
                            members,
                            origin: prev_origin,
                            origin_by: prev_by,
                            roster: roster.clone(),
                            last_change: Some(change.clone()),
                        },
                    );
                }
                self.emit(
                    CitizenEventKind::CircleRekeyed {
                        circle_id,
                        members,
                        change,
                        roster,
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
                {
                    let mut st = self.state.lock().await;
                    st.seat_offer = Some(SeatOfferSnapshot {
                        from: from.clone(),
                        table: table.clone(),
                    });
                }
                self.emit(CitizenEventKind::SeatOffered { from, table }, true)
                    .await;
            }
            Event::FileRequested {
                id,
                from,
                name,
                size,
                focused,
                auto,
            } => {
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
                                focused,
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
                        focused,
                        auto,
                    },
                    true,
                )
                .await;
            }
            Event::FileAccepted { id, from, name } => {
                let job = {
                    let mut st = self.state.lock().await;
                    st.outbound_pending.remove(&id)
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
                        citizen.stream_outbound_file(fname, payload).await;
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
                self.emit(CitizenEventKind::FileDelivered { id, from, name }, true)
                    .await;
            }
            Event::FileChunk { id, name, data, .. } => {
                let mut st = self.state.lock().await;
                if !st.inbound_files.contains_key(&id) {
                    match open_unique_received_file(&self.received_dir, &name) {
                        Ok((file, path)) => {
                            st.inbound_files.insert(id, InboundFileSlot::Open { file, path });
                        }
                        Err(err) => {
                            st.inbound_files.insert(id, InboundFileSlot::Dead);
                            drop(st);
                            self.emit(
                                CitizenEventKind::Notice {
                                    message: format!("Failed to create received file {name}: {err}"),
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
                    st.pending_files.remove(&id);
                    st.outbound_pending.remove(&id);
                    if let Some(InboundFileSlot::Open { file, path }) = st.inbound_files.remove(&id) {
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
                self.emit(CitizenEventKind::KeyLockDegraded, false).await;
            }
            _ => {}
        }
    }

    async fn stream_outbound_file(&self, name: String, payload: OutboundFilePayload) {
        match payload {
            OutboundFilePayload::Path { path, total } => {
                let mut f = match tokio::fs::File::open(&path).await {
                    Ok(f) => f,
                    Err(e) => {
                        self.emit(
                            CitizenEventKind::Notice {
                                message: format!("Cannot open {}: {e}", path.display()),
                            },
                            true,
                        )
                        .await;
                        return;
                    }
                };
                if let Ok(meta) = f.metadata().await
                    && meta.len() != total
                {
                    self.emit(
                        CitizenEventKind::Notice {
                            message: format!(
                                "File {name} size changed on disk (declared {total}, now {})",
                                meta.len()
                            ),
                        },
                        true,
                    )
                    .await;
                    let _ = self.person.file_abort().await;
                    return;
                }
                let mut buf = vec![0u8; FILE_CHUNK_SIZE];
                loop {
                    match f.read(&mut buf).await {
                        Ok(0) => break,
                        Ok(n) => {
                            if let Err(e) = self.person.file_chunk(&buf[..n]).await {
                                self.emit(
                                    CitizenEventKind::Notice {
                                        message: format!("File chunk error for {name}: {e}"),
                                    },
                                    true,
                                )
                                .await;
                                return;
                            }
                        }
                        Err(e) => {
                            self.emit(
                                CitizenEventKind::Notice {
                                    message: format!("Read error for {name}: {e}"),
                                },
                                true,
                            )
                            .await;
                            let _ = self.person.file_abort().await;
                            return;
                        }
                    }
                }
                if let Err(e) = self.person.file_end().await {
                    self.emit(
                        CitizenEventKind::Notice {
                            message: format!("File end error for {name}: {e}"),
                        },
                        true,
                    )
                    .await;
                }
            }
            OutboundFilePayload::Bytes { data } => {
                for chunk in data.chunks(FILE_CHUNK_SIZE) {
                    if let Err(e) = self.person.file_chunk(chunk).await {
                        self.emit(
                            CitizenEventKind::Notice {
                                message: format!("File chunk error for {name}: {e}"),
                            },
                            true,
                        )
                        .await;
                        return;
                    }
                }
                if let Err(e) = self.person.file_end().await {
                    self.emit(
                        CitizenEventKind::Notice {
                            message: format!("File end error for {name}: {e}"),
                        },
                        true,
                    )
                    .await;
                }
            }
        }
    }

    // --- Symmetric Citizen Actions ---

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

    pub async fn focus_peer(&self, peer: &str) -> Result<(u64, String), String> {
        let id = self.resolve_peer_id(peer).await?;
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

    pub async fn await_secret(&self, secret: &str) {
        self.person.expect_secret(secret.as_bytes()).await;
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

    pub async fn form_circle(
        &self,
        members: Vec<String>,
        seats: Option<&str>,
    ) -> Result<usize, String> {
        let seats_override = match seats {
            Some("open") | Some("stage") | Some("开台") => Some(e2ee::person::SEATS_OPEN),
            Some("closed") | Some("封桌") => Some(e2ee::person::SEATS_CLOSED),
            _ => None,
        };
        if members.is_empty() {
            self.person
                .form_circle_seats(seats_override)
                .await
                .map_err(|e| e.to_string())
        } else {
            self.person
                .form_circle_subset(&members, seats_override)
                .await
                .map_err(|e| e.to_string())
        }
    }

    pub async fn circle_speak(&self, text: &str, circle_id: Option<u64>) -> Result<(), String> {
        let target_circle = match circle_id {
            Some(cid) => {
                self.person
                    .circle_speak_in(cid, text)
                    .await
                    .map_err(|e| e.to_string())?;
                Some(cid)
            }
            None => {
                self.person
                    .circle_speak(text)
                    .await
                    .map_err(|e| e.to_string())?;
                self.state.lock().await.active_circle
            }
        };
        self.emit(
            CitizenEventKind::SelfCircleSpoke {
                circle_id: target_circle,
                text: text.to_string(),
            },
            false,
        )
        .await;
        Ok(())
    }

    pub async fn direct_speak(&self, text: &str, peer: Option<&str>) -> Result<(), String> {
        let (peer_id, peer_name) = if let Some(p) = peer {
            self.focus_peer(p).await?
        } else {
            let roster = self.person.roster().await;
            let focused = roster
                .into_iter()
                .find(|r| r.focused)
                .ok_or_else(|| "No focused peer".to_string())?;
            (focused.id, focused.name)
        };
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
        if let Some(p) = peer {
            self.focus_peer(p).await?;
        }
        self.person
            .bring(expected)
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn sit(&self, name_override: Option<&str>) -> Result<(), String> {
        self.person
            .sit(name_override)
            .await
            .map_err(|e| e.to_string())?;
        self.state.lock().await.seat_offer = None;
        Ok(())
    }

    pub async fn sas_word(&self, circle_id: Option<u64>) -> Result<serde_json::Value, String> {
        let report = self
            .person
            .sas_word_in(circle_id)
            .await
            .map_err(|e| e.to_string())?;
        Ok(serde_json::json!({
            "p2p": report.p2p.map(|(peer, word)| serde_json::json!({ "peer": peer, "word": word })),
            "circle": report.circle.map(|(members, word)| serde_json::json!({ "members": members, "word": word })),
        }))
    }

    pub async fn send_file_path(&self, path: &Path, peer: Option<&str>) -> Result<String, String> {
        let peer_id = if let Some(p) = peer {
            self.focus_peer(p).await?.0
        } else {
            self.person
                .roster()
                .await
                .into_iter()
                .find(|r| r.focused)
                .map(|r| r.id)
                .ok_or_else(|| "No focused peer".to_string())?
        };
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

        {
            let mut st = self.state.lock().await;
            st.outbound_pending.insert(
                peer_id,
                (
                    fname.clone(),
                    OutboundFilePayload::Path {
                        path: path.to_path_buf(),
                        total,
                    },
                ),
            );
        }

        if let Err(e) = self.person.file_begin(&fname, total).await {
            self.state.lock().await.outbound_pending.remove(&peer_id);
            return Err(e.to_string());
        }
        Ok(fname)
    }

    pub async fn send_file_bytes(
        &self,
        filename: String,
        data: Vec<u8>,
        peer: Option<&str>,
    ) -> Result<String, String> {
        let peer_id = if let Some(p) = peer {
            self.focus_peer(p).await?.0
        } else {
            self.person
                .roster()
                .await
                .into_iter()
                .find(|r| r.focused)
                .map(|r| r.id)
                .ok_or_else(|| "No focused peer".to_string())?
        };
        let safe_name = sanitize_filename(&filename);
        let total = data.len() as u64;

        {
            let mut st = self.state.lock().await;
            st.outbound_pending.insert(
                peer_id,
                (safe_name.clone(), OutboundFilePayload::Bytes { data }),
            );
        }

        if let Err(e) = self.person.file_begin(&safe_name, total).await {
            self.state.lock().await.outbound_pending.remove(&peer_id);
            return Err(e.to_string());
        }
        Ok(safe_name)
    }

    pub async fn file_yes(&self, peer: Option<&str>) -> Result<String, String> {
        let peer_id = if let Some(p) = peer {
            Some(self.focus_peer(p).await?.0)
        } else {
            self.person
                .roster()
                .await
                .into_iter()
                .find(|r| r.focused)
                .map(|r| r.id)
        };
        let fname = self.person.file_yes().await.map_err(|e| e.to_string())?;
        if let Some(id) = peer_id {
            self.state.lock().await.pending_files.remove(&id);
        }
        Ok(fname)
    }

    pub async fn file_no(&self, peer: Option<&str>) -> Result<String, String> {
        let peer_id = if let Some(p) = peer {
            Some(self.focus_peer(p).await?.0)
        } else {
            self.person
                .roster()
                .await
                .into_iter()
                .find(|r| r.focused)
                .map(|r| r.id)
        };
        let res = self.person.file_no().await.map_err(|e| e.to_string())?;
        if let Some(id) = peer_id {
            let mut st = self.state.lock().await;
            st.pending_files.remove(&id);
            st.outbound_pending.remove(&id);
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
        let peer_id = if let Some(p) = peer {
            self.focus_peer(p).await?.0
        } else {
            self.person
                .roster()
                .await
                .into_iter()
                .find(|r| r.focused)
                .map(|r| r.id)
                .ok_or_else(|| "No focused peer".to_string())?
        };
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
        self.state
            .lock()
            .await
            .receive_policies
            .insert(peer_id, policy_str.to_string());
        Ok(())
    }

    pub async fn call_yes(&self, id: u64) -> Result<String, String> {
        self.person.call_yes(id).await.map_err(|e| e.to_string())
    }

    pub async fn call_no(&self, id: u64) -> Result<String, String> {
        self.person.call_no(id).await.map_err(|e| e.to_string())
    }

    pub async fn set_call_receive(&self, policy_str: &str) -> Result<(), String> {
        let policy = match policy_str {
            "ask" => Receive::Ask,
            "always" => Receive::Always,
            "never" => Receive::Never,
            _ => return Err("Policy must be one of: ask, always, never".to_string()),
        };
        self.person.set_call_receive(policy).await;
        Ok(())
    }

    /// Unified consent acceptance: explicit call_id -> call_yes; explicit peer -> file_yes;
    /// otherwise resolves unambiguously across pending calls & focused file request.
    pub async fn yes_unified(
        &self,
        call_id: Option<u64>,
        peer: Option<&str>,
    ) -> Result<(&'static str, String), String> {
        if let Some(cid) = call_id {
            let from = self.call_yes(cid).await?;
            return Ok(("call", from));
        }
        if peer.is_some() {
            let fname = self.file_yes(peer).await?;
            return Ok(("file", fname));
        }
        let calls = self.person.pending_calls().await;
        let has_file = self.person.has_pending_file_question().await;
        match (calls.len(), has_file) {
            (0, true) => Ok(("file", self.file_yes(None).await?)),
            (1, false) => Ok(("call", self.call_yes(calls[0].id).await?)),
            (0, false) => Err("No pending incoming call or file request".to_string()),
            _ => {
                let mut list: Vec<String> = calls
                    .iter()
                    .map(|c| format!("call #{} ({})", c.id, c.from))
                    .collect();
                if has_file {
                    list.push("focused file request".to_string());
                }
                Err(format!(
                    "Multiple pending requests ({}); specify call_id or peer",
                    list.join(", ")
                ))
            }
        }
    }

    /// Unified consent decline: explicit call_id -> call_no; explicit peer -> file_no;
    /// otherwise resolves unambiguously across pending calls & focused file transaction.
    pub async fn no_unified(
        &self,
        call_id: Option<u64>,
        peer: Option<&str>,
    ) -> Result<(&'static str, String), String> {
        if let Some(cid) = call_id {
            let from = self.call_no(cid).await?;
            return Ok(("call", format!("rejected call #{cid} from {from}")));
        }
        if peer.is_some() {
            let detail = self.file_no(peer).await?;
            return Ok(("file", detail));
        }
        let calls = self.person.pending_calls().await;
        let has_file = self.person.has_file_transaction().await;
        match (calls.len(), has_file) {
            (0, true) => Ok(("file", self.file_no(None).await?)),
            (1, false) => {
                let cid = calls[0].id;
                let from = self.call_no(cid).await?;
                Ok(("call", format!("rejected call #{cid} from {from}")))
            }
            (0, false) => Err("No ringing call or active file transaction".to_string()),
            _ => {
                let mut list: Vec<String> = calls
                    .iter()
                    .map(|c| format!("call #{} ({})", c.id, c.from))
                    .collect();
                if has_file {
                    list.push("focused file transaction".to_string());
                }
                Err(format!(
                    "Multiple active items ({}); specify call_id or peer",
                    list.join(", ")
                ))
            }
        }
    }

    pub async fn set_receive_scope(
        &self,
        scope: Option<&str>,
        policy_str: &str,
        peer: Option<&str>,
    ) -> Result<(), String> {
        match scope.unwrap_or("file") {
            "call" => self.set_call_receive(policy_str).await,
            "file" => self.set_receive(policy_str, peer).await,
            other => Err(format!("Scope must be 'call' or 'file', got '{other}'")),
        }
    }

    pub async fn leave_circle(&self, circle_id: u64) -> Result<(), String> {
        self.person
            .leave_circle(circle_id)
            .await
            .map_err(|e| e.to_string())?;
        {
            let mut st = self.state.lock().await;
            st.circles.remove(&circle_id);
            if st.active_circle == Some(circle_id) {
                st.active_circle = st.circles.keys().copied().max();
            }
        }
        self.emit(CitizenEventKind::SelfCircleLeft { circle_id }, false)
            .await;
        Ok(())
    }

    pub async fn bye(&self, peer: Option<&str>) -> Result<String, String> {
        let peer_id = if let Some(p) = peer {
            Some(self.focus_peer(p).await?.0)
        } else {
            self.person
                .roster()
                .await
                .into_iter()
                .find(|r| r.focused)
                .map(|r| r.id)
        };
        let left_circles: Vec<u64> = {
            let st = self.state.lock().await;
            st.circles.keys().copied().collect()
        };
        let who = self.person.bye().await.map_err(|e| e.to_string())?;
        {
            let mut st = self.state.lock().await;
            st.circles.clear();
            st.active_circle = None;
        }
        for cid in left_circles {
            self.emit(CitizenEventKind::SelfCircleLeft { circle_id: cid }, false)
                .await;
        }
        if let Some(pid) = peer_id {
            self.emit(
                CitizenEventKind::SelfDirectLeft {
                    peer_id: pid,
                    peer_name: who.clone(),
                },
                false,
            )
            .await;
        }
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
    if let Ok(f) = File::options().write(true).create_new(true).open(&candidate) {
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
