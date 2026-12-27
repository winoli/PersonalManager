#![allow(dead_code)]

use crate::application::task_service::{Clock, SystemClock};
use chrono::{DateTime, Duration, Utc};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

pub const MEDIA_TOKEN_TTL_SECONDS: i64 = 30 * 60;
pub const DEFAULT_MEDIA_TOKENS_PER_REGISTRATION: usize = 2_000;
pub const DEFAULT_MEDIA_TOKENS_GLOBAL: usize = 10_000;
pub const MEDIA_TOKEN_HEX_LEN: usize = 64;
pub const MEDIA_PROBE_BYTES: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MediaKind {
    Png,
    Jpeg,
    Webp,
    Gif,
    Mp4,
    Webm,
}

impl MediaKind {
    pub fn from_extension(path: &std::path::Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        match extension.as_str() {
            "png" => Some(Self::Png),
            "jpg" | "jpeg" => Some(Self::Jpeg),
            "webp" => Some(Self::Webp),
            "gif" => Some(Self::Gif),
            "mp4" => Some(Self::Mp4),
            "webm" => Some(Self::Webm),
            _ => None,
        }
    }

    pub fn mime_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Webp => "image/webp",
            Self::Gif => "image/gif",
            Self::Mp4 => "video/mp4",
            Self::Webm => "video/webm",
        }
    }

    pub fn matches_magic(self, header: &[u8]) -> bool {
        match self {
            Self::Png => header.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]),
            Self::Jpeg => header.starts_with(&[0xFF, 0xD8, 0xFF]),
            Self::Gif => header.starts_with(b"GIF87a") || header.starts_with(b"GIF89a"),
            Self::Webp => {
                header.len() >= 12 && &header[0..4] == b"RIFF" && &header[8..12] == b"WEBP"
            }
            Self::Mp4 => header.len() >= 8 && &header[4..8] == b"ftyp",
            Self::Webm => {
                header.starts_with(&[0x1A, 0x45, 0xDF, 0xA3])
                    && header.windows(4).any(|window| window == b"webm")
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaFileIdentity {
    pub size_bytes: u64,
    pub modified_nanos: u128,
    pub created_nanos: u128,
}

impl MediaFileIdentity {
    pub fn from_metadata(metadata: &std::fs::Metadata) -> Self {
        fn nanos(time: std::io::Result<std::time::SystemTime>) -> u128 {
            time.ok()
                .and_then(|value| value.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        }
        Self {
            size_bytes: metadata.len(),
            modified_nanos: nanos(metadata.modified()),
            created_nanos: nanos(metadata.created()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaTokenSpec {
    pub registration_id: String,
    pub path: std::path::PathBuf,
    pub kind: MediaKind,
    pub size_bytes: u64,
    pub identity: MediaFileIdentity,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssuedMediaToken {
    pub token: String,
    pub expires_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaTokenEntry {
    pub registration_id: String,
    pub path: std::path::PathBuf,
    pub kind: MediaKind,
    pub size_bytes: u64,
    pub identity: MediaFileIdentity,
    pub expires_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaTokenError {
    Unknown,
    WrongRegistration,
    Expired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaTokenLimits {
    pub per_registration: usize,
    pub global: usize,
}

impl Default for MediaTokenLimits {
    fn default() -> Self {
        Self {
            per_registration: DEFAULT_MEDIA_TOKENS_PER_REGISTRATION,
            global: DEFAULT_MEDIA_TOKENS_GLOBAL,
        }
    }
}

struct TokenRecord {
    registration_id: String,
    path: PathBuf,
    kind: MediaKind,
    size_bytes: u64,
    identity: MediaFileIdentity,
    expires_at: DateTime<Utc>,
    last_used: u64,
}

impl TokenRecord {
    fn entry(&self) -> MediaTokenEntry {
        MediaTokenEntry {
            registration_id: self.registration_id.clone(),
            path: self.path.clone(),
            kind: self.kind,
            size_bytes: self.size_bytes,
            identity: self.identity,
            expires_at: self.expires_at,
        }
    }
}

struct StoreState {
    entries: HashMap<String, TokenRecord>,
    global_order: BTreeMap<u64, String>,
    per_registration_order: HashMap<String, BTreeMap<u64, String>>,
    sequence: u64,
    limits: MediaTokenLimits,
}

fn remove_token(state: &mut StoreState, token: &str) -> Option<TokenRecord> {
    let record = state.entries.remove(token)?;
    state.global_order.remove(&record.last_used);
    let mut registration_empty = false;
    if let Some(order) = state.per_registration_order.get_mut(&record.registration_id) {
        order.remove(&record.last_used);
        registration_empty = order.is_empty();
    }
    if registration_empty {
        state.per_registration_order.remove(&record.registration_id);
    }
    Some(record)
}

fn evict_oldest_global(state: &mut StoreState) {
    let oldest = state
        .global_order
        .iter()
        .next()
        .map(|(sequence, token)| (*sequence, token.clone()));
    if let Some((_, token)) = oldest {
        remove_token(state, &token);
    }
}

fn evict_oldest_for_registration(state: &mut StoreState, registration_id: &str) {
    let oldest = state
        .per_registration_order
        .get(registration_id)
        .and_then(|order| order.iter().next().map(|(sequence, token)| (*sequence, token.clone())));
    if let Some((_, token)) = oldest {
        remove_token(state, &token);
    }
}

pub struct MediaTokenStore {
    clock: Arc<dyn Clock>,
    state: Mutex<StoreState>,
}

impl MediaTokenStore {
    pub fn new() -> Self {
        Self::with_clock(Arc::new(SystemClock))
    }

    pub fn with_clock(clock: Arc<dyn Clock>) -> Self {
        Self::with_limits(clock, MediaTokenLimits::default())
    }

    pub fn with_limits(clock: Arc<dyn Clock>, limits: MediaTokenLimits) -> Self {
        Self {
            clock,
            state: Mutex::new(StoreState {
                entries: HashMap::new(),
                global_order: BTreeMap::new(),
                per_registration_order: HashMap::new(),
                sequence: 0,
                limits,
            }),
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, StoreState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn issue(&self, spec: MediaTokenSpec) -> IssuedMediaToken {
        let mut state = self.lock_state();
        let now = self.clock.now();
        let limits = state.limits;

        if limits.per_registration > 0 {
            while state
                .per_registration_order
                .get(&spec.registration_id)
                .map_or(0, BTreeMap::len)
                >= limits.per_registration
            {
                evict_oldest_for_registration(&mut state, &spec.registration_id);
            }
        }
        if limits.global > 0 {
            while state.entries.len() >= limits.global {
                evict_oldest_global(&mut state);
            }
        }

        let token = loop {
            let candidate = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
            if !state.entries.contains_key(&candidate) {
                break candidate;
            }
        };
        state.sequence += 1;
        let sequence = state.sequence;
        let expires_at = now + Duration::seconds(MEDIA_TOKEN_TTL_SECONDS);
        state.global_order.insert(sequence, token.clone());
        state
            .per_registration_order
            .entry(spec.registration_id.clone())
            .or_default()
            .insert(sequence, token.clone());
        state.entries.insert(
            token.clone(),
            TokenRecord {
                registration_id: spec.registration_id,
                path: spec.path,
                kind: spec.kind,
                size_bytes: spec.size_bytes,
                identity: spec.identity,
                expires_at,
                last_used: sequence,
            },
        );
        IssuedMediaToken { token, expires_at }
    }

    fn lookup_locked(
        &self,
        state: &mut StoreState,
        token: &str,
        expected_registration_id: Option<&str>,
    ) -> Result<MediaTokenEntry, MediaTokenError> {
        let now = self.clock.now();
        let (expired, registration_id, old_sequence) = {
            let Some(record) = state.entries.get(token) else {
                return Err(MediaTokenError::Unknown);
            };
            (
                now >= record.expires_at,
                record.registration_id.clone(),
                record.last_used,
            )
        };
        if expired {
            remove_token(state, token);
            return Err(MediaTokenError::Expired);
        }
        if let Some(expected) = expected_registration_id {
            if expected != registration_id {
                return Err(MediaTokenError::WrongRegistration);
            }
        }

        state.sequence += 1;
        let sequence = state.sequence;
        let expires_at = now + Duration::seconds(MEDIA_TOKEN_TTL_SECONDS);
        state.global_order.remove(&old_sequence);
        state.global_order.insert(sequence, token.to_string());
        if let Some(order) = state.per_registration_order.get_mut(&registration_id) {
            order.remove(&old_sequence);
            order.insert(sequence, token.to_string());
        }
        let Some(record) = state.entries.get_mut(token) else {
            return Err(MediaTokenError::Unknown);
        };
        record.last_used = sequence;
        record.expires_at = expires_at;
        Ok(record.entry())
    }

    pub fn lookup(
        &self,
        token: &str,
        registration_id: &str,
    ) -> Result<MediaTokenEntry, MediaTokenError> {
        let mut state = self.lock_state();
        self.lookup_locked(&mut state, token, Some(registration_id))
    }

    pub fn resolve_for(
        &self,
        token: &str,
        expected_registration_id: Option<&str>,
    ) -> Result<MediaTokenEntry, MediaTokenError> {
        let mut state = self.lock_state();
        self.lookup_locked(&mut state, token, expected_registration_id)
    }

    pub fn revoke_token(&self, token: &str) -> bool {
        let mut state = self.lock_state();
        remove_token(&mut state, token).is_some()
    }

    pub fn revoke_registration(&self, registration_id: &str) -> usize {
        let mut state = self.lock_state();
        let Some(order) = state.per_registration_order.remove(registration_id) else {
            return 0;
        };
        let mut removed = 0;
        for (_, token) in order {
            if remove_token(&mut state, &token).is_some() {
                removed += 1;
            }
        }
        removed
    }

    pub fn revoke_all(&self) -> usize {
        let mut state = self.lock_state();
        let removed = state.entries.len();
        state.entries.clear();
        state.global_order.clear();
        state.per_registration_order.clear();
        removed
    }
}

impl Default for MediaTokenStore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::task_service::Clock;
    use chrono::{DateTime, Duration, Utc};
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    struct TestClock {
        now: Mutex<DateTime<Utc>>,
    }

    impl TestClock {
        fn new() -> Self {
            Self {
                now: Mutex::new("2026-01-01T00:00:00Z".parse().unwrap()),
            }
        }

        fn advance(&self, seconds: i64) {
            let mut current = self.now.lock().unwrap();
            *current += Duration::seconds(seconds);
        }
    }

    impl Clock for TestClock {
        fn now(&self) -> DateTime<Utc> {
            *self.now.lock().unwrap()
        }
    }

    fn identity() -> MediaFileIdentity {
        MediaFileIdentity {
            size_bytes: 4,
            modified_nanos: 100,
            created_nanos: 50,
        }
    }

    fn spec(registration_id: &str, file: &str) -> MediaTokenSpec {
        MediaTokenSpec {
            registration_id: registration_id.to_string(),
            path: PathBuf::from(file),
            kind: MediaKind::Png,
            size_bytes: 4,
            identity: identity(),
        }
    }

    #[test]
    fn media_kind_whitelist_matches_extension_and_magic() {
        assert_eq!(MediaKind::from_extension(Path::new("A.PNG")), Some(MediaKind::Png));
        assert_eq!(MediaKind::from_extension(Path::new("a.jpg")), Some(MediaKind::Jpeg));
        assert_eq!(MediaKind::from_extension(Path::new("a.jpeg")), Some(MediaKind::Jpeg));
        assert_eq!(MediaKind::from_extension(Path::new("a.webp")), Some(MediaKind::Webp));
        assert_eq!(MediaKind::from_extension(Path::new("a.gif")), Some(MediaKind::Gif));
        assert_eq!(MediaKind::from_extension(Path::new("a.mp4")), Some(MediaKind::Mp4));
        assert_eq!(MediaKind::from_extension(Path::new("a.webm")), Some(MediaKind::Webm));
        assert_eq!(MediaKind::from_extension(Path::new("a.txt")), None);
        assert_eq!(MediaKind::from_extension(Path::new("a.png.exe")), None);
        assert_eq!(MediaKind::from_extension(Path::new("a.svg")), None);
        assert_eq!(MediaKind::from_extension(Path::new("png")), None);

        assert_eq!(MediaKind::Png.mime_type(), "image/png");
        assert_eq!(MediaKind::Jpeg.mime_type(), "image/jpeg");
        assert_eq!(MediaKind::Webp.mime_type(), "image/webp");
        assert_eq!(MediaKind::Gif.mime_type(), "image/gif");
        assert_eq!(MediaKind::Mp4.mime_type(), "video/mp4");
        assert_eq!(MediaKind::Webm.mime_type(), "video/webm");

        let png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0];
        let jpeg = [0xFF, 0xD8, 0xFF, 0xE0, 0, 0];
        let gif = b"GIF89a\x01\x00";
        let gif87 = b"GIF87a\x01\x00";
        let webp = b"RIFF\x10\x00\x00\x00WEBPVP8 ";
        let mp4 = b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00";
        let webm = b"\x1A\x45\xDF\xA3\x9F\x42\x86\x81\x01\x42\x82\x84webm\x42\x87";
        assert!(MediaKind::Png.matches_magic(&png));
        assert!(MediaKind::Jpeg.matches_magic(&jpeg));
        assert!(MediaKind::Gif.matches_magic(gif));
        assert!(MediaKind::Gif.matches_magic(gif87));
        assert!(MediaKind::Webp.matches_magic(webp));
        assert!(MediaKind::Mp4.matches_magic(mp4));
        assert!(MediaKind::Webm.matches_magic(webm));

        assert!(!MediaKind::Png.matches_magic(&jpeg));
        assert!(!MediaKind::Jpeg.matches_magic(&png));
        assert!(!MediaKind::Gif.matches_magic(b"GIF00a"));
        assert!(!MediaKind::Webp.matches_magic(b"RIFF\x10\x00\x00\x00WAVEfmt "));
        assert!(!MediaKind::Mp4.matches_magic(b"\x00\x00\x00\x18img "));
        assert!(!MediaKind::Webm.matches_magic(b"\x1A\x45\xDF\xA3\x42\x82\x84matr"));
        assert!(!MediaKind::Png.matches_magic(b"short"));
        assert!(!MediaKind::Webm.matches_magic(&[]));
    }

    #[test]
    fn issued_tokens_are_registration_bound_and_slide_ttl() {
        let clock = Arc::new(TestClock::new());
        let store = MediaTokenStore::with_clock(clock.clone());
        let issued = store.issue(spec("reg-a", r"C:\media\a.png"));
        assert_eq!(issued.token.len(), MEDIA_TOKEN_HEX_LEN);
        assert!(issued.token.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(
            issued.expires_at,
            clock.now() + Duration::seconds(MEDIA_TOKEN_TTL_SECONDS)
        );

        let entry = store.lookup(&issued.token, "reg-a").unwrap();
        assert_eq!(entry.registration_id, "reg-a");
        assert_eq!(entry.path, PathBuf::from(r"C:\media\a.png"));
        assert_eq!(entry.kind, MediaKind::Png);
        assert_eq!(entry.size_bytes, 4);
        assert_eq!(entry.identity, identity());

        assert_eq!(
            store.lookup(&issued.token, "reg-b").unwrap_err(),
            MediaTokenError::WrongRegistration
        );
        clock.advance(29 * 60);
        let renewed = store.lookup(&issued.token, "reg-a").unwrap();
        assert_eq!(
            renewed.expires_at,
            clock.now() + Duration::seconds(MEDIA_TOKEN_TTL_SECONDS)
        );
        clock.advance(29 * 60);
        assert!(store.lookup(&issued.token, "reg-a").is_ok());
        clock.advance(30 * 60 + 1);
        assert_eq!(
            store.lookup(&issued.token, "reg-a").unwrap_err(),
            MediaTokenError::Expired
        );

        assert_eq!(
            store.lookup("not-a-token", "reg-a").unwrap_err(),
            MediaTokenError::Unknown
        );
        let unknown = "a".repeat(MEDIA_TOKEN_HEX_LEN);
        assert_eq!(
            store.lookup(&unknown, "reg-a").unwrap_err(),
            MediaTokenError::Unknown
        );
    }

    #[test]
    fn wrong_registration_rejection_does_not_renew_the_token() {
        let clock = Arc::new(TestClock::new());
        let store = MediaTokenStore::with_clock(clock.clone());
        let issued = store.issue(spec("reg-a", r"C:\media\a.png"));
        clock.advance(29 * 60);
        assert_eq!(
            store.lookup(&issued.token, "reg-b").unwrap_err(),
            MediaTokenError::WrongRegistration
        );
        clock.advance(2 * 60);
        assert_eq!(
            store.lookup(&issued.token, "reg-a").unwrap_err(),
            MediaTokenError::Expired
        );
    }

    #[test]
    fn revocation_is_immediate_for_token_registration_and_all() {
        let clock = Arc::new(TestClock::new());
        let store = MediaTokenStore::with_clock(clock.clone());
        let a1 = store.issue(spec("reg-a", r"C:\media\a1.png"));
        let a2 = store.issue(spec("reg-a", r"C:\media\a2.png"));
        let b1 = store.issue(spec("reg-b", r"C:\media\b.png"));

        assert!(store.revoke_token(&a1.token));
        assert!(!store.revoke_token(&a1.token));
        assert_eq!(
            store.lookup(&a1.token, "reg-a").unwrap_err(),
            MediaTokenError::Unknown
        );
        assert!(store.lookup(&a2.token, "reg-a").is_ok());

        assert_eq!(store.revoke_registration("reg-a"), 1);
        assert_eq!(
            store.lookup(&a2.token, "reg-a").unwrap_err(),
            MediaTokenError::Unknown
        );
        assert!(store.lookup(&b1.token, "reg-b").is_ok());
        assert_eq!(store.revoke_registration("missing"), 0);

        let b2 = store.issue(spec("reg-b", r"C:\media\b2.png"));
        let c1 = store.issue(spec("reg-c", r"C:\media\c.png"));
        assert_eq!(store.revoke_all(), 3);
        assert!(store.lookup(&b1.token, "reg-b").is_err());
        assert!(store.lookup(&b2.token, "reg-b").is_err());
        assert!(store.lookup(&c1.token, "reg-c").is_err());
        assert_eq!(store.revoke_all(), 0);
    }

    #[test]
    fn lru_caps_evict_oldest_per_registration_and_globally() {
        let clock = Arc::new(TestClock::new());
        let per_reg = MediaTokenStore::with_limits(
            clock.clone(),
            MediaTokenLimits {
                per_registration: 2,
                global: 10,
            },
        );
        let a1 = per_reg.issue(spec("reg-a", r"C:\media\a1.png"));
        let a2 = per_reg.issue(spec("reg-a", r"C:\media\a2.png"));
        assert!(per_reg.lookup(&a1.token, "reg-a").is_ok());
        let a3 = per_reg.issue(spec("reg-a", r"C:\media\a3.png"));
        assert_eq!(
            per_reg.lookup(&a2.token, "reg-a").unwrap_err(),
            MediaTokenError::Unknown
        );
        assert!(per_reg.lookup(&a1.token, "reg-a").is_ok());
        assert!(per_reg.lookup(&a3.token, "reg-a").is_ok());

        let global = MediaTokenStore::with_limits(
            clock.clone(),
            MediaTokenLimits {
                per_registration: 10,
                global: 3,
            },
        );
        let x1 = global.issue(spec("reg-x", r"C:\media\x1.png"));
        let x2 = global.issue(spec("reg-y", r"C:\media\x2.png"));
        let x3 = global.issue(spec("reg-z", r"C:\media\x3.png"));
        assert!(global.lookup(&x2.token, "reg-y").is_ok());
        let x4 = global.issue(spec("reg-w", r"C:\media\x4.png"));
        assert_eq!(
            global.lookup(&x1.token, "reg-x").unwrap_err(),
            MediaTokenError::Unknown
        );
        assert!(global.lookup(&x2.token, "reg-y").is_ok());
        assert!(global.lookup(&x3.token, "reg-z").is_ok());
        assert!(global.lookup(&x4.token, "reg-w").is_ok());
    }

    #[test]
    fn default_limits_match_protocol_caps() {
        let limits = MediaTokenLimits::default();
        assert_eq!(limits.per_registration, 2_000);
        assert_eq!(limits.global, 10_000);
        assert_eq!(MEDIA_TOKEN_TTL_SECONDS, 1_800);
        assert_eq!(MEDIA_TOKEN_HEX_LEN, 64);
        assert_eq!(MEDIA_PROBE_BYTES, 64);
    }
}
