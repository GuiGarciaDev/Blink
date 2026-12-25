//! Friend-to-friend connections.
//!
//! Friends stay connected while the app runs, so sharing starts without any connection setup.
//! Relay servers may help two PCs find each other, but video is only ever sent on a direct path.
use crate::{audio::Sound, code, keys::Hotkey, log, profile::Profile, rate::{Queue, Rate}, room::{MAX_PEOPLE, Member, clean_name}, share::{Frame, ShareCtl}};
use anyhow::{Context, Result, anyhow, bail};
use bytes::{BufMut, Bytes, BytesMut};
use iroh::{
    address_lookup::{N0_DNS_PKARR_RELAY_PROD, PkarrRelayClient},
    Endpoint, EndpointAddr, EndpointId, RelayMode,
    endpoint::{Connection, ConnectionError, QuicTransportConfig, RecvStream, SendStream, VarInt, presets},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    net::SocketAddr,
    sync::{Arc, Mutex, atomic::Ordering},
    time::{Duration, Instant},
};
use tokio::sync::{oneshot, mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel}};

const ALPN: &[u8] = b"blink/2";
/// Goes up whenever old and new copies of Blink can no longer talk to each other.
const INVITE_VERSION: u32 = 2;
const INVITE_PREFIX: &str = "blink2.";
const STREAM_CONTROL: u8 = 1;
const STREAM_VIDEO: u8 = 2;
const DATAGRAM_SOUND: u8 = 3;
const VIDEO_HEADER: usize = 18;
const SOUND_HEADER: usize = 17;

// Why a connection was closed. The other side acts on these.
const CLOSE_ERROR: u32 = 0;
const CLOSE_BAD_INVITE: u32 = 1;
/// "We are not in the same room (any more)."
const CLOSE_NOT_MEMBER: u32 = 2;
const CLOSE_FULL: u32 = 3;

const MAX_FRAME: usize = 16 << 20;
const MAX_CONTROL: usize = 64 << 10;
/// A frame that takes longer than this to deliver means the link is overloaded.
const LATE: Duration = Duration::from_millis(250);

pub enum Cmd {
    NewInvite,
    Join(String),
    ShareStart { title: String, ctl: Arc<ShareCtl> },
    ShareStop,
    Watch(EndpointId),
    Unwatch(EndpointId),
    Video(Frame),
    Sound(Sound),
    /// Leaves the room, or closes it if it's yours.
    Leave,
    Remove(EndpointId),
    SaveKeys([Hotkey; 2]),
    SaveSmooth(bool),
    SaveOffered,
    SaveVolumes(Vec<(EndpointId, u32)>),
    Internal(Internal),
}

pub enum Internal {
    Connected { conn: Connection, dialed: bool, token: Option<String>, addrs: Vec<SocketAddr> },
    /// Is this PC in the room, or holding a valid invite? Answers with a close code if not.
    Check { id: EndpointId, name: String, token: Option<String>, reply: oneshot::Sender<Result<(), u32>> },
    Ready { conn: Connection, ctrl: UnboundedSender<Msg>, name: String, joining: bool, addrs: Vec<SocketAddr> },
    Message { id: EndpointId, conn: usize, msg: Msg },
    Lost { id: EndpointId, conn: usize },
    /// The other side says we don't share a room.
    NotMember(EndpointId),
    JoinFailed(String),
    /// A short code was published (or not) and can be handed out.
    CodeReady { code: String, result: Result<String> },
    /// Time to check whether the connection keeps up.
    CheckRate,
    /// Time to publish waiting codes again.
    Republish,
    /// The viewer lost track and needs a full picture.
    AskKey(EndpointId),
}

#[derive(Debug)]
pub enum Event {
    Invite(String),
    /// Someone came in (`mine`) or you entered their room.
    Joined { name: String, mine: bool },
    Room { mine: bool, others: Vec<(EndpointId, String)> },
    Removed,
    Problem(String),
    Online { id: EndpointId, name: String },
    Offline { id: EndpointId },
    Live { id: EndpointId, title: String },
    Ended { id: EndpointId },
    Watchers(u32),
}

/// For the log: no invite codes or window titles.
pub fn describe(e: &Event) -> String {
    match e {
        Event::Invite(_) => "invite created".into(),
        Event::Joined { .. } => "joined".into(),
        Event::Room { others, .. } => format!("room has {} people", others.len() + 1),
        Event::Removed => "no longer in the room".into(),
        Event::Problem(s) => format!("problem: {s}"),
        Event::Online { id, .. } => format!("{} online", id.fmt_short()),
        Event::Offline { id } => format!("{} offline", id.fmt_short()),
        Event::Live { id, .. } => format!("{} live", id.fmt_short()),
        Event::Ended { id } => format!("{} stopped sharing", id.fmt_short()),
        Event::Watchers(n) => format!("{n} watchers"),
    }
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "t")]
pub enum Msg {
    Hello { name: String, token: Option<String> },
    Live { title: String },
    Stopped,
    Watch,
    Unwatch,
    NeedKey,
    NoDirectPath,
    /// The room's official member list.
    Roster { version: u64, members: Vec<Member> },
}

/// Puts incoming frames back in order for the viewer.
pub struct Sink {
    pub from: EndpointId,
    next: Option<u64>,
    waiting: BTreeMap<u64, Frame>,
    out: Box<dyn FnMut(Frame) + Send>,
    sound: Box<dyn FnMut(Sound) + Send>,
}

impl Sink {
    pub fn new(from: EndpointId, out: Box<dyn FnMut(Frame) + Send>, sound: Box<dyn FnMut(Sound) + Send>) -> Self {
        Self { from, next: None, waiting: BTreeMap::new(), out, sound }
    }

    fn push(&mut self, f: Frame) {
        if self.next.is_some_and(|n| f.seq < n) {
            return;
        }
        self.waiting.insert(f.seq, f);
        // A keyframe needs nothing before it, so jump straight to the newest one.
        if let Some(k) = self.waiting.values().rev().find(|f| f.key).map(|f| f.seq) {
            if self.next != Some(k) && self.next.is_none_or(|n| !self.waiting.contains_key(&n)) {
                self.waiting = self.waiting.split_off(&k);
                self.next = Some(k);
            }
        }
        while let Some(f) = self.next.and_then(|n| self.waiting.remove(&n)) {
            self.next = Some(f.seq + 1);
            (self.out)(f);
        }
        while self.waiting.len() > 240 {
            self.waiting.pop_first();
        }
    }
}

pub type SharedSink = Arc<Mutex<Option<Sink>>>;

#[derive(Clone)]
pub struct Net {
    tx: UnboundedSender<Cmd>,
    pub sink: SharedSink,
}

impl Net {
    pub fn send(&self, c: Cmd) {
        let _ = self.tx.send(c);
    }
}

struct Link {
    conn: Connection,
    ctrl: UnboundedSender<Msg>,
}

#[derive(Default)]
struct Peer {
    links: Vec<Link>,
    /// They are watching us.
    watching: bool,
    need_key: bool,
    in_flight: Arc<Mutex<BTreeMap<u64, Instant>>>,
    no_direct_since: Option<Instant>,
    warned: bool,
    queue: Queue,
}

struct Actor {
    ep: Endpoint,
    offline_mode: bool,
    profile: Profile,
    peers: HashMap<EndpointId, Peer>,
    online: Arc<Mutex<HashMap<EndpointId, usize>>>,
    /// Last known addresses per friend, shared with the redial loops.
    addrs: Arc<Mutex<HashMap<EndpointId, Vec<SocketAddr>>>>,
    /// Looks up short codes. Absent when running without outside servers.
    codes: Option<PkarrRelayClient>,
    redial: HashMap<EndpointId, tokio::task::AbortHandle>,
    share: Option<(String, Arc<ShareCtl>)>,
    rate: Option<Rate>,
    tx: UnboundedSender<Cmd>,
    sink: SharedSink,
    events: Box<dyn Fn(Event) + Send>,
}

/// `offline_mode` uses no outside servers at all, which works on one PC or a home network.
pub async fn start(
    profile: Profile,
    offline_mode: bool,
    events: Box<dyn Fn(Event) + Send>,
) -> Result<Net> {
    let mut cubic = noq_proto::congestion::CubicConfig::default();
    // Lets the first full picture leave at once instead of trickling out.
    cubic.initial_window(128 * 1024);
    let transport = QuicTransportConfig::builder()
        .keep_alive_interval(Duration::from_secs(4))
        .max_idle_timeout(Some(Duration::from_secs(12).try_into()?))
        .max_concurrent_uni_streams(VarInt::from_u32(1024))
        .congestion_controller_factory(Arc::new(cubic))
        .build();
    let secret = profile.secret()?;
    let build = |port: u16| -> Result<iroh::endpoint::Builder> {
        let b = if offline_mode {
            Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled)
        } else {
            Endpoint::builder(presets::N0)
        };
        Ok(b.secret_key(secret.clone())
            .alpns(vec![ALPN.to_vec()])
            .transport_config(transport.clone())
            .clear_ip_transports()
            .bind_addr(SocketAddr::from(([0, 0, 0, 0], port)))?
            .bind_addr_with_opts(
                SocketAddr::from(([0u16; 8], port)),
                iroh::endpoint::BindOpts::default().set_is_required(false),
            )?)
    };
    let ep = match build(profile.port())?.bind().await {
        Ok(ep) => ep,
        // Something else took our port; any other one works too.
        Err(_) => build(0)?.bind().await.map_err(|e| anyhow!("could not open a network socket: {e}"))?,
    };

    let codes = match ep.dns_resolver() {
        Ok(dns) if !offline_mode => {
            Some(PkarrRelayClient::new(N0_DNS_PKARR_RELAY_PROD.parse()?, ep.tls_config().clone(), dns.clone()))
        }
        _ => None,
    };
    let (tx, rx) = unbounded_channel();
    let republish = tx.clone();
    tokio::spawn(async move {
        while republish.send(Cmd::Internal(Internal::Republish)).is_ok() {
            tokio::time::sleep(Duration::from_secs(1800)).await;
        }
    });
    let sink: SharedSink = Arc::default();
    let actor = Actor {
        ep: ep.clone(),
        offline_mode,
        profile,
        peers: HashMap::new(),
        online: Arc::default(),
        addrs: Arc::default(),
        codes,
        redial: HashMap::new(),
        share: None,
        rate: None,
        tx: tx.clone(),
        sink: sink.clone(),
        events,
    };
    let accept_tx = tx.clone();
    tokio::spawn(async move {
        while let Some(incoming) = ep.accept().await {
            let tx = accept_tx.clone();
            tokio::spawn(async move {
                if let Ok(conn) = incoming.await {
                    let _ = tx.send(Cmd::Internal(Internal::Connected {
                        conn, dialed: false, token: None, addrs: vec![],
                    }));
                }
            });
        }
    });
    tokio::spawn(actor.run(rx));
    Ok(Net { tx, sink })
}

/// For the log. Codes are secret and the clipboard may hold anything, so this never quotes them.
fn describe_rejected(text: &str) -> String {
    let prefix = text.match_indices("blink").find_map(|(i, w)| {
        let (v, _) = text[i + w.len()..].split_once('.')?;
        v.parse::<u32>().ok().map(|v| (i, v))
    });
    let n = text.chars().count();
    match prefix {
        Some((i, v)) => format!("{n} characters, prefix blink{v}. at position {i}"),
        None => format!("{n} characters, no blink prefix"),
    }
}

/// Finds the code even if it was copied together with other text.
fn parse_invite(text: &str) -> Result<(EndpointId, String, Vec<SocketAddr>)> {
    let found = text.match_indices("blink").find_map(|(i, w)| {
        let (version, rest) = text[i + w.len()..].split_once('.')?;
        Some((version.parse::<u32>().ok()?, rest))
    });
    let Some((version, rest)) = found else {
        bail!("That isn't an invite code. It should look like K7QM-2XRD");
    };
    if version < INVITE_VERSION {
        bail!("Can't join: your friend has an older Blink. Send them your Blink.exe");
    }
    if version > INVITE_VERSION {
        bail!("Can't join: your Blink is older than your friend's. Ask them for their Blink.exe");
    }
    let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || ".~:[]".contains(c))).unwrap_or(rest.len());
    let mut parts = rest[..end].split('~');
    let (id, token) = parts
        .next()
        .and_then(|p| p.split_once('.'))
        .context("The invite code is incomplete. Copy all of it")?;
    let token = token.trim_end_matches('.');
    let id = EndpointId::from_z32(id).map_err(|_| anyhow!("The invite code is damaged. Copy it again"))?;
    let addrs = parts.filter_map(|a| a.parse().ok()).collect();
    Ok((id, token.to_string(), addrs))
}

/// True once packets go straight to the friend's PC and not through a relay.
fn is_direct(conn: &Connection) -> bool {
    conn.paths().iter().any(|p| p.is_selected() && p.is_ip())
}

async fn dial(ep: &Endpoint, id: EndpointId, addrs: &[SocketAddr]) -> Result<Connection> {
    let mut addr = EndpointAddr::new(id);
    for a in addrs {
        addr = addr.with_ip_addr(*a);
    }
    match tokio::time::timeout(Duration::from_secs(15), ep.connect(addr, ALPN)).await {
        Ok(Ok(c)) => Ok(c),
        Ok(Err(e)) => bail!("{e}"),
        Err(_) => bail!("no answer"),
    }
}

impl Actor {
    async fn run(mut self, mut rx: UnboundedReceiver<Cmd>) {
        self.room_changed(Duration::ZERO);
        while let Some(cmd) = rx.recv().await {
            match cmd {
                Cmd::NewInvite => self.new_invite(),
                Cmd::Join(code) => self.join(&code),
                Cmd::ShareStart { title, ctl } => {
                    self.rate = Some(Rate::new(self.profile.video().0, Instant::now()));
                    let (tx, c) = (self.tx.clone(), ctl.clone());
                    tokio::spawn(async move {
                        while !c.stopped() && tx.send(Cmd::Internal(Internal::CheckRate)).is_ok() {
                            tokio::time::sleep(Duration::from_millis(15)).await;
                        }
                    });
                    self.share = Some((title.clone(), ctl));
                    for p in self.peers.values_mut() {
                        p.watching = false;
                    }
                    self.broadcast(|| Msg::Live { title: title.clone() });
                }
                Cmd::ShareStop => {
                    self.share = None;
                    for p in self.peers.values_mut() {
                        p.watching = false;
                    }
                    self.broadcast(|| Msg::Stopped);
                }
                Cmd::Watch(id) => self.tell(&id, Msg::Watch),
                Cmd::Unwatch(id) => self.tell(&id, Msg::Unwatch),
                Cmd::Video(f) => self.send_video(f),
                Cmd::Sound(s) => self.send_sound(s),
                Cmd::Leave => {
                    self.profile.edit_room(|r| {
                        r.leave();
                        true
                    });
                    self.profile.drop_invites();
                    self.room_changed(Duration::ZERO);
                }
                Cmd::SaveSmooth(on) => self.profile.set_smooth(on),
                Cmd::SaveOffered => self.profile.set_offered(),
                Cmd::SaveVolumes(v) => self.profile.set_volumes(v),
                Cmd::SaveKeys(k) => {
                    if let Err(e) = self.profile.set_keys(k) {
                        self.emit(Event::Problem(format!("Couldn't save the shortcuts: {e}")));
                    }
                }
                Cmd::Remove(id) => {
                    if self.profile.edit_room(|r| r.remove(&id)) {
                        self.room_changed(Duration::ZERO);
                    }
                }
                Cmd::Internal(i) => self.internal(i),
            }
        }
    }

    fn emit(&self, e: Event) {
        (self.events)(e)
    }

    fn new_invite(&mut self) {
        let room = self.profile.room();
        if let Some(o) = room.owner() {
            let name = room.member(&o).map_or("the room's creator", |m| m.name.as_str());
            return self.emit(Event::Problem(format!("Only {name} can invite people to this room")));
        }
        if room.is_full() {
            return self.emit(Event::Problem(format!("The room is full ({MAX_PEOPLE} people)")));
        }
        if let Some(client) = self.codes.clone() {
            let (tx, me) = (self.tx.clone(), self.ep.id());
            tokio::spawn(async move {
                let code = code::generate();
                let result = match code::publish(&client, &code, me).await {
                    Ok(()) => code::token(&code).await,
                    Err(e) => Err(e),
                };
                let _ = tx.send(Cmd::Internal(Internal::CodeReady { code, result }));
            });
            return;
        }
        match self.profile.new_invite() {
            Ok(token) => {
                let mut code = format!("{INVITE_PREFIX}{}.{token}", self.ep.id().to_z32());
                if self.offline_mode {
                    for a in self.ep.addr().ip_addrs() {
                        code += &format!("~{a}");
                    }
                }
                self.emit(Event::Invite(code));
            }
            Err(e) => self.emit(Event::Problem(format!("Could not create an invite: {e}"))),
        }
    }

    fn join(&mut self, text: &str) {
        if !self.profile.room().others().is_empty() {
            return self.emit(Event::Problem("Leave your current room before joining another".into()));
        }
        let short = code::find(text);
        let long = match &short {
            Some(_) => None,
            // Long codes are lower case, but the entry field capitalises everything.
            None => match parse_invite(&text.to_lowercase()) {
                Ok(x) => Some(x),
                Err(e) => {
                    log!("invite rejected: {}", describe_rejected(&text.to_lowercase()));
                    return self.emit(Event::Problem(format!("{e}")));
                }
            },
        };
        let (ep, tx, codes) = (self.ep.clone(), self.tx.clone(), self.codes.clone());
        tokio::spawn(async move {
            let find = async {
                let (id, token, addrs) = match (short, long, codes) {
                    (Some(c), _, Some(client)) => {
                        let (id, token) = code::resolve(&client, &c).await?;
                        (id, token, vec![])
                    }
                    (_, Some(x), _) => x,
                    _ => bail!("Short codes don't work with --local-only"),
                };
                if id == ep.id() {
                    bail!("That's your own invite code");
                }
                let conn = dial(&ep, id, &addrs).await.map_err(|e| {
                    log!("join: {e:#}");
                    anyhow!("Found the room, but couldn't connect. Is Blink open on your friend's PC?")
                })?;
                anyhow::Ok(Internal::Connected { conn, dialed: true, token: Some(token), addrs })
            };
            let msg = find.await.unwrap_or_else(|e| Internal::JoinFailed(e.to_string()));
            let _ = tx.send(Cmd::Internal(msg));
        });
    }

    /// Brings connections in line with the member list, and tells the UI and the others.
    /// New members get `grace` to finish joining before we try to call them back.
    fn room_changed(&mut self, grace: Duration) {
        let others = self.profile.room().others().to_vec();
        let gone: Vec<_> = self.redial.keys().filter(|id| !others.iter().any(|m| m.id == **id)).copied().collect();
        for id in gone {
            if let Some(t) = self.redial.remove(&id) {
                t.abort();
            }
            self.addrs.lock().unwrap().remove(&id);
            self.online.lock().unwrap().remove(&id);
            if let Some(p) = self.peers.remove(&id) {
                for l in p.links {
                    l.conn.close(VarInt::from_u32(CLOSE_NOT_MEMBER), b"not in the same room");
                }
                self.emit(Event::Offline { id });
            }
        }
        self.update_watchers();
        for m in &others {
            self.addrs.lock().unwrap().insert(m.id, m.addrs.clone());
            if !self.redial.contains_key(&m.id) {
                let t = self.keep_connected(m.id, grace);
                self.redial.insert(m.id, t);
            }
        }
        self.emit(Event::Room {
            mine: self.profile.room().is_mine(),
            others: others.iter().map(|m| (m.id, m.name.clone())).collect(),
        });
        if self.profile.room().is_mine() {
            for m in &others {
                self.send_roster(&m.id);
            }
        }
    }

    fn send_roster(&self, to: &EndpointId) {
        let me = Member { id: self.ep.id(), name: self.profile.name().into(), addrs: vec![] };
        let (version, members) = self.profile.room().roster(me);
        self.tell(to, Msg::Roster { version, members });
    }

    /// Redials whenever there is no live connection to this member.
    fn keep_connected(&self, id: EndpointId, grace: Duration) -> tokio::task::AbortHandle {
        let (ep, tx, online) = (self.ep.clone(), self.tx.clone(), self.online.clone());
        let addrs = self.addrs.clone();
        tokio::spawn(async move {
            tokio::time::sleep(grace).await;
            let mut wait = 1;
            loop {
                let known = addrs.lock().unwrap().get(&id).cloned().unwrap_or_default();
                let up = online.lock().unwrap().get(&id).is_some_and(|n| *n > 0);
                if up {
                    wait = 1;
                } else if let Ok(conn) = dial(&ep, id, &known).await {
                    let _ = tx.send(Cmd::Internal(Internal::Connected {
                        conn, dialed: true, token: None, addrs: vec![],
                    }));
                    wait = 2;
                } else {
                    wait = (wait * 2).min(30);
                }
                tokio::time::sleep(Duration::from_secs(wait)).await;
            }
        })
        .abort_handle()
    }

    fn tell(&self, id: &EndpointId, m: Msg) {
        if let Some(l) = self.peers.get(id).and_then(|p| p.links.last()) {
            let _ = l.ctrl.send(m);
        }
    }

    fn broadcast(&self, m: impl Fn() -> Msg) {
        for l in self.peers.values().filter_map(|p| p.links.last()) {
            let _ = l.ctrl.send(m());
        }
    }

    fn update_watchers(&self) {
        let n = self.peers.values().filter(|p| p.watching).count() as u32;
        if let Some((_, ctl)) = &self.share {
            if ctl.watchers.swap(n, Ordering::Relaxed) != n {
                self.emit(Event::Watchers(n));
            }
            ctl.wake();
        }
    }

    fn internal(&mut self, i: Internal) {
        match i {
            Internal::CodeReady { code, result } => match result {
                Ok(token) => match self.profile.add_invite(token, Some(code.clone())) {
                    Ok(()) => self.emit(Event::Invite(code::pretty(&code))),
                    Err(e) => self.emit(Event::Problem(format!("Could not save the invite: {e}"))),
                },
                Err(e) => {
                    log!("publishing a code failed: {e:#}");
                    self.emit(Event::Problem("Couldn't create a code. Check your internet connection".into()));
                }
            },
            Internal::CheckRate => self.check_rate(),
            Internal::Republish => {
                let (codes, client, me) = (self.profile.open_codes(), self.codes.clone(), self.ep.id());
                if let Some(client) = client.filter(|_| self.profile.room().is_mine()) {
                    tokio::spawn(async move {
                        for c in codes {
                            let _ = code::publish(&client, &c, me).await;
                        }
                    });
                }
            }
            Internal::JoinFailed(e) => self.emit(Event::Problem(e)),
            Internal::AskKey(id) => self.tell(&id, Msg::NeedKey),
            Internal::Connected { conn, dialed, token, addrs } => {
                let id = conn.remote_id();
                let joining = token.is_some();
                let (tx, me, sink) = (self.tx.clone(), self.profile.name().to_string(), self.sink.clone());
                tokio::spawn(async move {
                    let hs = handshake(&conn, dialed, token, me, &tx);
                    let done = tokio::time::timeout(Duration::from_secs(10), hs).await;
                    match done.map_err(|_| anyhow!("timed out")).and_then(|r| r) {
                        Ok((ctrl, name, recv)) => {
                            let _ = tx.send(Cmd::Internal(Internal::Ready {
                                conn: conn.clone(), ctrl, name, joining, addrs,
                            }));
                            serve(conn, recv, tx, sink).await;
                        }
                        Err(e) => {
                            log!("connection with {} refused: {e}", id.fmt_short());
                            let theirs = close_code(&conn);
                            let ours = e.downcast_ref::<Refused>().map_or(CLOSE_ERROR, |r| r.0);
                            conn.close(VarInt::from_u32(ours), b"refused");
                            if joining {
                                let why = match theirs {
                                    Some(CLOSE_FULL) => format!("That room is full ({MAX_PEOPLE} people)"),
                                    Some(CLOSE_BAD_INVITE) => "That invite was already used or has expired".into(),
                                    _ => "Couldn't join the room. Try the code again".to_string(),
                                };
                                let _ = tx.send(Cmd::Internal(Internal::JoinFailed(why)));
                            } else if theirs == Some(CLOSE_NOT_MEMBER) {
                                let _ = tx.send(Cmd::Internal(Internal::NotMember(id)));
                            }
                        }
                    }
                });
            }
            Internal::Check { id, name, token, reply } => {
                let _ = reply.send(self.admit(id, name, token));
            }
            Internal::Ready { conn, ctrl, name, joining, addrs } => self.register(conn, ctrl, name, joining, addrs),
            Internal::NotMember(id) => self.not_member(id),
            Internal::Lost { id, conn } => {
                let Some(p) = self.peers.get_mut(&id) else { return };
                p.links.retain(|l| l.conn.stable_id() != conn);
                self.online.lock().unwrap().insert(id, p.links.len());
                if p.links.is_empty() {
                    self.peers.remove(&id);
                    self.emit(Event::Offline { id });
                    self.update_watchers();
                }
            }
            Internal::Message { id, conn, msg } => self.message(id, conn, msg),
        }
    }

    fn admit(&mut self, id: EndpointId, name: String, token: Option<String>) -> Result<(), u32> {
        if self.profile.room().member(&id).is_some() {
            return Ok(());
        }
        let Some(token) = token else { return Err(CLOSE_NOT_MEMBER) };
        if !self.profile.room().is_mine() || !self.profile.has_invite(&token) {
            return Err(CLOSE_BAD_INVITE);
        }
        let m = Member { id, name: name.clone(), addrs: vec![] };
        if !self.profile.edit_room(|r| r.add(m)) {
            // The invite stays valid for when there is space again.
            return Err(CLOSE_FULL);
        }
        self.profile.use_invite(&token);
        self.emit(Event::Joined { name, mine: true });
        self.room_changed(Duration::from_secs(4));
        Ok(())
    }

    /// A PC told us that we don't share a room. Only the creator can say that about us, and
    /// everyone can say it about themselves.
    fn not_member(&mut self, id: EndpointId) {
        let owner = self.profile.room().owner();
        if owner == Some(id) {
            self.profile.edit_room(|r| {
                r.leave();
                true
            });
            self.emit(Event::Removed);
            self.room_changed(Duration::ZERO);
        } else if owner.is_none() && self.profile.edit_room(|r| r.remove(&id)) {
            self.room_changed(Duration::ZERO);
        }
    }

    fn message(&mut self, id: EndpointId, conn: usize, msg: Msg) {
        let Some(p) = self.peers.get_mut(&id) else { return };
        if !p.links.iter().any(|l| l.conn.stable_id() == conn) {
            return;
        }
        match msg {
            Msg::Hello { .. } => {}
            Msg::Roster { version, members } => {
                let me = self.ep.id();
                if self.profile.edit_room(|r| r.apply(id, version, members, me)) {
                    self.room_changed(Duration::ZERO);
                }
            }
            Msg::Live { title } => self.emit(Event::Live { id, title }),
            Msg::Stopped => self.emit(Event::Ended { id }),
            Msg::Watch if self.share.is_some() => {
                p.watching = true;
                p.need_key = true;
                p.no_direct_since = None;
                p.warned = false;
                self.request_key();
                self.update_watchers();
            }
            Msg::Watch => {}
            Msg::Unwatch => {
                p.watching = false;
                self.update_watchers();
            }
            Msg::NeedKey => {
                p.need_key = true;
                self.request_key();
            }
            Msg::NoDirectPath => self.emit(Event::Problem(
                "No direct connection to this friend is possible from this network".into(),
            )),
        }
    }

    fn request_key(&self) {
        if let Some((_, ctl)) = &self.share {
            ctl.force_key.store(true, Ordering::Relaxed);
            ctl.wake();
        }
    }

    /// Adjusts the bitrate to what the connection takes without making anything else wait.
    fn check_rate(&mut self) {
        let (Some((_, ctl)), Some(rate)) = (&self.share, &mut self.rate) else { return };
        let now = Instant::now();
        let mut worst = Duration::ZERO;
        for p in self.peers.values_mut().filter(|p| p.watching) {
            let Some(conn) = p.links.last().map(|l| &l.conn).filter(|c| is_direct(c)) else { continue };
            let Some(rtt) = conn.paths().iter().find(|x| x.is_selected()).map(|x| x.rtt()) else { continue };
            let oldest = p.in_flight.lock().unwrap().values().next().map(|t| t.elapsed());
            worst = worst.max(p.queue.delay(now, rtt, oldest));
        }
        // Nothing to learn about the connection while nobody is watching.
        if ctl.watchers.load(Ordering::Relaxed) > 0 {
            rate.update(now, worst);
        }
        ctl.kbps.store(rate.kbps, Ordering::Relaxed);
        if ctl.pause.swap(rate.pause, Ordering::Relaxed) && !rate.pause {
            ctl.wake();
        }
    }

    fn send_video(&mut self, f: Frame) {
        let Some((_, ctl)) = self.share.clone() else { return };
        let mut want_key = false;
        for p in self.peers.values_mut().filter(|p| p.watching) {
            let Some(link) = p.links.last() else { continue };
            if !is_direct(&link.conn) {
                p.need_key = true;
                want_key = true;
                let since = *p.no_direct_since.get_or_insert_with(Instant::now);
                if since.elapsed() > Duration::from_secs(10) && !p.warned {
                    p.warned = true;
                    let _ = link.ctrl.send(Msg::NoDirectPath);
                }
                continue;
            }
            p.no_direct_since = None;

            let (count, oldest) = {
                let q = p.in_flight.lock().unwrap();
                (q.len(), q.values().next().map(|t| t.elapsed()))
            };
            let rtt = link.conn.paths().iter().find(|x| x.is_selected()).map(|x| x.rtt());
            if oldest.is_some_and(|t| t > LATE + rtt.unwrap_or_default() * 2) {
                // Too slow: skip ahead to a fresh picture instead of falling behind.
                p.need_key = true;
            }
            if p.need_key {
                if count > 0 && oldest.is_some_and(|t| t > LATE) {
                    continue;
                }
                if !f.key {
                    want_key = true;
                    continue;
                }
                p.need_key = false;
            }
            p.in_flight.lock().unwrap().insert(f.seq, Instant::now());
            tokio::spawn(send_frame(link.conn.clone(), f.clone(), p.in_flight.clone()));
        }
        if want_key && !f.key {
            ctl.force_key.store(true, Ordering::Relaxed);
        }
    }

    /// Sound goes out as small independent packets: a lost one is skipped, never waited for.
    fn send_sound(&mut self, s: Sound) {
        if self.share.is_none() {
            return;
        }
        let mut b = BytesMut::with_capacity(SOUND_HEADER + s.data.len());
        b.put_u8(DATAGRAM_SOUND);
        b.put_u64_le(s.seq);
        b.put_u64_le(s.captured_us);
        b.put_slice(&s.data);
        let b = b.freeze();
        for l in self.peers.values().filter(|p| p.watching).filter_map(|p| p.links.last()) {
            if is_direct(&l.conn) {
                let _ = l.conn.send_datagram(b.clone());
            }
        }
    }

    fn register(&mut self, conn: Connection, ctrl: UnboundedSender<Msg>, name: String, joining: bool, addrs: Vec<SocketAddr>) {
        let id = conn.remote_id();
        if joining && self.profile.room().member(&id).is_none() {
            let owner = Member { id, name: name.clone(), addrs };
            if self.profile.edit_room(|r| r.enter(owner)) {
                self.profile.drop_invites();
                self.emit(Event::Joined { name: name.clone(), mine: false });
            }
        }
        if self.profile.room().member(&id).is_none() {
            conn.close(VarInt::from_u32(CLOSE_NOT_MEMBER), b"not in the same room");
            return;
        }
        self.profile.edit_room(|r| r.rename(&id, &name));
        if let Some((title, _)) = &self.share {
            let _ = ctrl.send(Msg::Live { title: title.clone() });
        }
        let p = self.peers.entry(id).or_default();
        let direct = conn.paths().iter().find(|p| p.is_selected()).map(|p| p.remote_addr().clone());
        if let Some(iroh::TransportAddr::Ip(a)) = direct {
            self.profile.edit_room(|r| r.seen_at(&id, a));
        }
        let first = p.links.is_empty();
        p.links.push(Link { conn, ctrl });
        self.online.lock().unwrap().insert(id, p.links.len());
        if first {
            self.room_changed(Duration::from_secs(4));
            self.emit(Event::Online { id, name });
        } else if self.profile.room().is_mine() {
            self.send_roster(&id);
        }
    }
}

#[derive(Debug)]
struct Refused(u32);
impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(match self.0 {
            CLOSE_FULL => "the room is full",
            CLOSE_NOT_MEMBER => "not in this room",
            _ => "no valid invite",
        })
    }
}
impl std::error::Error for Refused {}

/// The reason the other side gave for hanging up, if it did.
fn close_code(conn: &Connection) -> Option<u32> {
    match conn.close_reason()? {
        ConnectionError::ApplicationClosed(c) => u32::try_from(c.error_code.into_inner()).ok(),
        _ => None,
    }
}

/// Nothing is shared with the other side, not even our name, until it is known to be allowed.
async fn handshake(
    conn: &Connection,
    dialed: bool,
    token: Option<String>,
    me: String,
    tx: &UnboundedSender<Cmd>,
) -> Result<(UnboundedSender<Msg>, String, RecvStream)> {
    let (ctrl, name, recv);
    if dialed {
        ctrl = open_control(conn, Msg::Hello { name: me, token }).await?;
        (name, _, recv) = read_hello(conn).await?;
    } else {
        let their_token;
        (name, their_token, recv) = read_hello(conn).await?;
        let (reply, answer) = oneshot::channel();
        let _ = tx.send(Cmd::Internal(Internal::Check {
            id: conn.remote_id(), name: name.clone(), token: their_token, reply,
        }));
        if let Err(code) = answer.await? {
            return Err(Refused(code).into());
        }
        ctrl = open_control(conn, Msg::Hello { name: me, token: None }).await?;
    }
    Ok((ctrl, name, recv))
}

async fn open_control(conn: &Connection, hello: Msg) -> Result<UnboundedSender<Msg>> {
    let mut s = conn.open_uni().await?;
    s.set_priority(10)?;
    s.write_all(&[STREAM_CONTROL]).await?;
    write_msg(&mut s, &hello).await?;
    let (tx, mut rx) = unbounded_channel::<Msg>();
    tokio::spawn(async move {
        while let Some(m) = rx.recv().await {
            if write_msg(&mut s, &m).await.is_err() {
                break;
            }
        }
    });
    Ok(tx)
}

async fn write_msg(s: &mut SendStream, m: &Msg) -> Result<()> {
    let body = serde_json::to_vec(m)?;
    let mut buf = (body.len() as u32).to_le_bytes().to_vec();
    buf.extend(body);
    Ok(s.write_all(&buf).await?)
}

async fn read_msg(r: &mut RecvStream) -> Result<Msg> {
    let mut len = [0; 4];
    r.read_exact(&mut len).await?;
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_CONTROL {
        bail!("oversized message");
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body).await?;
    Ok(serde_json::from_slice(&body)?)
}

async fn read_hello(conn: &Connection) -> Result<(String, Option<String>, RecvStream)> {
    let mut r = conn.accept_uni().await?;
    let mut kind = [0];
    r.read_exact(&mut kind).await?;
    match read_msg(&mut r).await? {
        Msg::Hello { name, token } if kind[0] == STREAM_CONTROL => {
            Ok((clean_name(&name), token, r))
        }
        _ => bail!("unexpected greeting"),
    }
}

/// Reads everything a connected friend sends until the connection ends.
async fn serve(conn: Connection, mut ctrl: RecvStream, tx: UnboundedSender<Cmd>, sink: SharedSink) {
    let (id, cid) = (conn.remote_id(), conn.stable_id());
    let ctrl_tx = tx.clone();
    let reader = tokio::spawn(async move {
        while let Ok(msg) = read_msg(&mut ctrl).await {
            let _ = ctrl_tx.send(Cmd::Internal(Internal::Message { id, conn: cid, msg }));
        }
    });
    let (sound_conn, sound_sink) = (conn.clone(), sink.clone());
    let sound = tokio::spawn(async move {
        while let Ok(b) = sound_conn.read_datagram().await {
            let Some(p) = decode_sound(b) else { continue };
            if let Some(s) = sound_sink.lock().unwrap().as_mut().filter(|s| s.from == id) {
                (s.sound)(p);
            }
        }
    });
    while let Ok(mut r) = conn.accept_uni().await {
        // Video is only accepted from the friend being watched right now.
        if !sink.lock().unwrap().as_ref().is_some_and(|s| s.from == id) {
            let _ = r.stop(VarInt::from_u32(0));
            continue;
        }
        let sink = sink.clone();
        tokio::spawn(async move {
            let Ok(buf) = r.read_to_end(MAX_FRAME).await else { return };
            let Some(f) = decode_frame(buf.into()) else { return };
            if let Some(s) = sink.lock().unwrap().as_mut().filter(|s| s.from == id) {
                s.push(f);
            }
        });
    }
    reader.abort();
    sound.abort();
    if close_code(&conn) == Some(CLOSE_NOT_MEMBER) {
        let _ = tx.send(Cmd::Internal(Internal::NotMember(id)));
    }
    let _ = tx.send(Cmd::Internal(Internal::Lost { id, conn: cid }));
}

fn decode_sound(b: Bytes) -> Option<Sound> {
    if b.len() <= SOUND_HEADER || b[0] != DATAGRAM_SOUND {
        return None;
    }
    Some(Sound {
        seq: u64::from_le_bytes(b[1..9].try_into().ok()?),
        captured_us: u64::from_le_bytes(b[9..17].try_into().ok()?),
        data: b.slice(SOUND_HEADER..),
    })
}

fn decode_frame(b: Bytes) -> Option<Frame> {
    if b.len() <= VIDEO_HEADER || b[0] != STREAM_VIDEO {
        return None;
    }
    Some(Frame {
        key: b[1] & 1 != 0,
        seq: u64::from_le_bytes(b[2..10].try_into().ok()?),
        captured_us: u64::from_le_bytes(b[10..18].try_into().ok()?),
        data: b.slice(VIDEO_HEADER..),
    })
}

async fn send_frame(conn: Connection, f: Frame, in_flight: Arc<Mutex<BTreeMap<u64, Instant>>>) {
    let send = async {
        let mut s = conn.open_uni().await?;
        let mut h = [0u8; VIDEO_HEADER];
        h[0] = STREAM_VIDEO;
        h[1] = f.key as u8;
        h[2..10].copy_from_slice(&f.seq.to_le_bytes());
        h[10..18].copy_from_slice(&f.captured_us.to_le_bytes());
        s.write_all(&h).await?;
        s.write_chunk(f.data.clone()).await?;
        s.finish()?;
        let _ = s.stopped().await;
        anyhow::Ok(())
    };
    let _ = send.await;
    in_flight.lock().unwrap().remove(&f.seq);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(seq: u64, key: bool) -> Frame {
        Frame { seq, key, captured_us: 0, data: Bytes::from_static(b"x") }
    }

    fn run(input: &[(u64, bool)]) -> Vec<u64> {
        let got = Arc::new(Mutex::new(vec![]));
        let g = got.clone();
        let id = SecretKeyForTest::id();
        let mut s = Sink::new(id, Box::new(move |f| g.lock().unwrap().push(f.seq)), Box::new(|_| {}));
        for (seq, key) in input {
            s.push(frame(*seq, *key));
        }
        drop(s);
        Arc::try_unwrap(got).unwrap().into_inner().unwrap()
    }

    struct SecretKeyForTest;
    impl SecretKeyForTest {
        fn id() -> EndpointId {
            iroh::SecretKey::from_bytes(&[7; 32]).public()
        }
    }

    #[test]
    fn frames_arriving_out_of_order_are_sorted() {
        assert_eq!(run(&[(6, false), (5, true), (8, false), (7, false)]), [5, 6, 7, 8]);
    }

    #[test]
    fn nothing_plays_before_a_keyframe() {
        assert_eq!(run(&[(1, false), (2, false), (3, true), (4, false)]), [3, 4]);
    }

    #[test]
    fn a_gap_waits_for_the_next_keyframe() {
        assert_eq!(run(&[(1, true), (2, false), (4, false), (5, false), (9, true), (10, false)]), [1, 2, 9, 10]);
    }

    #[test]
    fn an_early_keyframe_jumps_ahead() {
        assert_eq!(run(&[(1, true), (3, true), (2, false), (4, false)]), [1, 3, 4]);
    }

    #[test]
    fn invite_codes_round_trip_and_reject_junk() {
        let id = SecretKeyForTest::id();
        let code = format!("{INVITE_PREFIX}{}.abc~127.0.0.1:5000~[::1]:6000", id.to_z32());
        let (i, t, a) = parse_invite(&format!("  {code}\n")).unwrap();
        assert_eq!((i, t.as_str(), a.len()), (id, "abc", 2));
        // Copied together with the message around it.
        let chat = format!("Bruno: here you go `{INVITE_PREFIX}{}.abc`. see you", id.to_z32());
        assert_eq!(parse_invite(&chat).unwrap().1, "abc");
        let old = parse_invite(&format!("blink1.{}.abc", id.to_z32())).unwrap_err().to_string();
        assert!(old.contains("your friend has an older Blink"), "{old}");
        let new = parse_invite(&format!("blink9.{}.abc", id.to_z32())).unwrap_err().to_string();
        assert!(new.contains("your Blink is older"), "{new}");
        assert_eq!(describe_rejected("hi blink1.secret.token"), "22 characters, prefix blink1. at position 3");
        assert_eq!(describe_rejected("my password"), "11 characters, no blink prefix");
        assert!(parse_invite("hello").is_err());
        assert!(parse_invite("blink2.zzz.abc").is_err());
    }
}
