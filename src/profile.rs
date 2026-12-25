//! What the app remembers between runs: identity, room, pending invites, settings.
use anyhow::{Context, Result};
use crate::{keys::{self, Hotkey}, room::Room};
use iroh::{EndpointId, SecretKey};
use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf, time::SystemTime};

/// Invites that nobody used stop working after this long.
const INVITE_LIFETIME_SECS: u64 = 48 * 3600;

/// "Smooth" video: less than half the pixels, so it needs less from both PCs and the connection.
const SMOOTH_HEIGHT: u32 = 720;
const SMOOTH_KBPS: u32 = 7000;

/// How to share: (highest kbps, frames per second, highest picture).
pub type Video = (u32, u32, u32);

#[derive(Serialize, Deserialize, Clone)]
struct Invite {
    token: String,
    created: u64,
    /// The short code, kept so it can be published again.
    #[serde(default)]
    code: Option<String>,
}

#[derive(Serialize, Deserialize, Clone)]
struct Data {
    secret: String,
    name: String,
    max_kbps: u32,
    fps: u32,
    max_height: u32,
    /// Fixed, so the address a friend remembers still works after a restart.
    port: u16,
    #[serde(default)]
    room: Room,
    /// Send game or app sound along with the picture.
    #[serde(default = "yes")]
    sound: bool,
    #[serde(default)]
    invites: Vec<Invite>,
    /// Shortcuts: share, watch.
    #[serde(default = "keys::defaults")]
    keys: [Hotkey; 2],
    /// Frame rate before picture quality.
    #[serde(default)]
    smooth: bool,
    /// Already offered a desktop icon and the like.
    #[serde(default)]
    offered: bool,
    /// How loud each friend was last set, in percent.
    #[serde(default)]
    volumes: Vec<(EndpointId, u32)>,
}

pub struct Profile {
    /// Held open while running: two copies with one identity would fight over everything.
    _lock: fs::File,
    path: PathBuf,
    data: Data,
}

fn yes() -> bool {
    true
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Waits a moment, in case an earlier copy is just closing.
fn lock(path: &std::path::Path) -> Result<fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    let mut tries = 0;
    loop {
        match fs::OpenOptions::new().create(true).write(true).truncate(false).share_mode(0).open(path) {
            Ok(f) => return Ok(f),
            Err(_) if tries < 15 => tries += 1,
            Err(e) => return Err(e).context("Blink is already open. Look for its icon near the clock"),
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

impl Profile {
    pub fn load(dir: PathBuf) -> Result<Self> {
        fs::create_dir_all(&dir)?;
        let lock = lock(&dir.join("lock"))?;
        let path = dir.join("profile.json");
        let data = if path.exists() {
            serde_json::from_slice(&fs::read(&path)?)
                .with_context(|| format!("{} is damaged", path.display()))?
        } else {
            Data {
                secret: hex(&SecretKey::generate().to_bytes()),
                name: std::env::var("USERNAME").unwrap_or_else(|_| "Friend".into()),
                max_kbps: 12_000,
                fps: 60,
                max_height: 1080,
                port: rand::random_range(20_000..48_000),
                room: Room::default(),
                sound: true,
                invites: vec![],
                keys: keys::DEFAULTS,
                smooth: false,
                offered: false,
                volumes: vec![],
            }
        };
        let p = Self { _lock: lock, path, data };
        p.save()?;
        Ok(p)
    }

    fn save(&self) -> Result<()> {
        // Write then rename, so a crash can't leave a half-written identity.
        let tmp = self.path.with_extension("tmp");
        fs::write(&tmp, serde_json::to_vec_pretty(&self.data)?)?;
        fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    pub fn secret(&self) -> Result<SecretKey> {
        self.data.secret.parse().ok().context("bad key in profile.json")
    }
    pub fn name(&self) -> &str {
        &self.data.name
    }
    pub fn set_name(&mut self, name: String) {
        self.data.name = name;
    }
    /// The video settings for "sharp" and "smooth".
    pub fn videos(&self) -> [Video; 2] {
        let d = &self.data;
        [(d.max_kbps, d.fps, d.max_height), (d.max_kbps.min(SMOOTH_KBPS), d.fps, d.max_height.min(SMOOTH_HEIGHT))]
    }
    pub fn video(&self) -> Video {
        self.videos()[self.data.smooth as usize]
    }
    pub fn smooth(&self) -> bool {
        self.data.smooth
    }
    pub fn set_smooth(&mut self, on: bool) {
        self.data.smooth = on;
        let _ = self.save();
    }
    pub fn offered(&self) -> bool {
        self.data.offered
    }
    pub fn set_offered(&mut self) {
        self.data.offered = true;
        let _ = self.save();
    }
    pub fn port(&self) -> u16 {
        self.data.port
    }
    pub fn room(&self) -> &Room {
        &self.data.room
    }
    /// Changes the room and saves if `f` reports a change.
    pub fn edit_room(&mut self, f: impl FnOnce(&mut Room) -> bool) -> bool {
        let changed = f(&mut self.data.room);
        if changed {
            let _ = self.save();
        }
        changed
    }
    pub fn sound(&self) -> bool {
        self.data.sound
    }
    pub fn keys(&self) -> [Hotkey; 2] {
        self.data.keys
    }
    pub fn set_keys(&mut self, keys: [Hotkey; 2]) -> Result<()> {
        self.data.keys = keys;
        self.save()
    }
    pub fn volumes(&self) -> &[(EndpointId, u32)] {
        &self.data.volumes
    }
    pub fn set_volumes(&mut self, v: Vec<(EndpointId, u32)>) {
        self.data.volumes = v;
        let _ = self.save();
    }
    pub fn drop_invites(&mut self) {
        self.data.invites.clear();
        let _ = self.save();
    }

    /// A long token for use without a lookup service.
    pub fn new_invite(&mut self) -> Result<String> {
        let token = hex(&rand::random::<[u8; 16]>());
        self.add_invite(token.clone(), None)?;
        Ok(token)
    }

    pub fn add_invite(&mut self, token: String, code: Option<String>) -> Result<()> {
        self.data.invites.retain(|i| now().saturating_sub(i.created) < INVITE_LIFETIME_SECS);
        self.data.invites.push(Invite { token, created: now(), code });
        self.save()
    }

    /// Short codes that are still waiting for a friend.
    pub fn open_codes(&self) -> Vec<String> {
        let fresh = |i: &&Invite| now().saturating_sub(i.created) < INVITE_LIFETIME_SECS;
        self.data.invites.iter().filter(fresh).filter_map(|i| i.code.clone()).collect()
    }

    pub fn has_invite(&self, token: &str) -> bool {
        self.data.invites.iter().any(|i| i.token == token && now().saturating_sub(i.created) < INVITE_LIFETIME_SECS)
    }

    /// Each invite lets exactly one friend in.
    pub fn use_invite(&mut self, token: &str) -> bool {
        let before = self.data.invites.len();
        self.data.invites.retain(|i| now().saturating_sub(i.created) < INVITE_LIFETIME_SECS);
        let valid = self.data.invites.iter().any(|i| i.token == token);
        self.data.invites.retain(|i| i.token != token);
        if self.data.invites.len() != before {
            let _ = self.save();
        }
        valid
    }
}
