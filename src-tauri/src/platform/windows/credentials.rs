//! Current-user Windows credential protection (DPAPI) and the protected
//! request-idempotency HMAC key store (doc/02 §13.1 v1.3, doc/03 §28.2).
//!
//! The request-idempotency key is random, never stored in plaintext, and is
//! protected with DPAPI in the current-user scope. If the protected key cannot
//! be read back the caller must fail closed (reject keyed replays) instead of
//! generating a fresh key and bypassing deduplication.
#![allow(dead_code)]

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use uuid::Uuid;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{
    BCryptGenRandom, CryptProtectData, CryptUnprotectData, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
    CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};

/// Size of the random request-idempotency HMAC key in bytes.
pub const REQUEST_KEY_BYTES: usize = 32;
const KEY_FILE_MAGIC: &[u8; 8] = b"PMPROT1\0";
/// Application-specific DPAPI entropy (binds ciphertext to this purpose).
const DPAPI_ENTROPY: &[u8] = b"PersonalManager.request-dedup.hmac.v1";
/// Separate DPAPI purpose for provider API keys / gateway secrets so a
/// request-dedup blob can never be unprotectable as a stored secret and vice
/// versa.
const SECRET_DPAPI_ENTROPY: &[u8] = b"PersonalManager.secret-store.v1";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialError {
    Protect(String),
    Unprotect(String),
    Random(String),
    Io(String),
    KeyUnavailable(String),
    InvalidKey(String),
}

impl fmt::Display for CredentialError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Protect(m) => write!(f, "credential protect failed: {m}"),
            Self::Unprotect(m) => write!(f, "credential unprotect failed: {m}"),
            Self::Random(m) => write!(f, "credential random failed: {m}"),
            Self::Io(m) => write!(f, "credential store io error: {m}"),
            Self::KeyUnavailable(m) => write!(f, "credential key unavailable: {m}"),
            Self::InvalidKey(m) => write!(f, "credential key invalid: {m}"),
        }
    }
}

impl std::error::Error for CredentialError {}

impl From<std::io::Error> for CredentialError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

/// Symmetric protection primitive. Production uses [`DpapiProtector`];
/// tests inject deterministic/failing implementations.
pub trait SecretProtector: Send + Sync {
    fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>, CredentialError>;
    fn unprotect(&self, ciphertext: &[u8]) -> Result<Vec<u8>, CredentialError>;
}

/// DPAPI protection scoped to the current Windows user (no `LOCAL_MACHINE`).
pub struct DpapiProtector;

/// DPAPI protection for stored application secrets (AI provider API keys),
/// bound to a distinct purpose entropy from the request-dedup HMAC key.
pub struct DpapiSecretProtector;

fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr() as *mut u8,
    }
}

fn take_blob(output: &CRYPT_INTEGER_BLOB) -> Vec<u8> {
    if output.pbData.is_null() || output.cbData == 0 {
        return Vec::new();
    }
    let bytes = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec();
    unsafe {
        let _ = LocalFree(Some(HLOCAL(output.pbData as *mut core::ffi::c_void)));
    }
    bytes
}

fn protect_with_entropy(plaintext: &[u8], entropy_bytes: &[u8]) -> Result<Vec<u8>, CredentialError> {
    let input = blob(plaintext);
    let entropy = blob(entropy_bytes);
    let mut output = CRYPT_INTEGER_BLOB::default();
    let result = unsafe {
        CryptProtectData(
            &input,
            None,
            Some(&entropy),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    result
        .map(|()| take_blob(&output))
        .map_err(|error| CredentialError::Protect(error.to_string()))
}

fn unprotect_with_entropy(
    ciphertext: &[u8],
    entropy_bytes: &[u8],
) -> Result<Vec<u8>, CredentialError> {
    if ciphertext.is_empty() {
        return Err(CredentialError::Unprotect(
            "empty protected blob".to_string(),
        ));
    }
    let input = blob(ciphertext);
    let entropy = blob(entropy_bytes);
    let mut output = CRYPT_INTEGER_BLOB::default();
    let result = unsafe {
        CryptUnprotectData(
            &input,
            None,
            Some(&entropy),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    result
        .map(|()| take_blob(&output))
        .map_err(|error| CredentialError::Unprotect(error.to_string()))
}

impl SecretProtector for DpapiProtector {
    fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>, CredentialError> {
        protect_with_entropy(plaintext, DPAPI_ENTROPY)
    }

    fn unprotect(&self, ciphertext: &[u8]) -> Result<Vec<u8>, CredentialError> {
        unprotect_with_entropy(ciphertext, DPAPI_ENTROPY)
    }
}

impl SecretProtector for DpapiSecretProtector {
    fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>, CredentialError> {
        protect_with_entropy(plaintext, SECRET_DPAPI_ENTROPY)
    }

    fn unprotect(&self, ciphertext: &[u8]) -> Result<Vec<u8>, CredentialError> {
        unprotect_with_entropy(ciphertext, SECRET_DPAPI_ENTROPY)
    }
}

pub fn dpapi_protect(plaintext: &[u8]) -> Result<Vec<u8>, CredentialError> {
    DpapiProtector.protect(plaintext)
}

pub fn dpapi_unprotect(ciphertext: &[u8]) -> Result<Vec<u8>, CredentialError> {
    DpapiProtector.unprotect(ciphertext)
}

/// Protect an application secret (e.g. AI provider API key) with the
/// secret-store purpose entropy. Fails closed when DPAPI is unavailable.
pub fn dpapi_protect_secret(plaintext: &[u8]) -> Result<Vec<u8>, CredentialError> {
    DpapiSecretProtector.protect(plaintext)
}

/// Unprotect an application secret previously protected by
/// [`dpapi_protect_secret`].
pub fn dpapi_unprotect_secret(ciphertext: &[u8]) -> Result<Vec<u8>, CredentialError> {
    DpapiSecretProtector.unprotect(ciphertext)
}

/// Cryptographically random bytes from the Windows system-preferred RNG.
pub fn random_bytes(len: usize) -> Result<Vec<u8>, CredentialError> {
    let mut buffer = vec![0u8; len];
    let status = unsafe {
        BCryptGenRandom(None, &mut buffer, BCRYPT_USE_SYSTEM_PREFERRED_RNG)
    };
    if status.0 < 0 {
        return Err(CredentialError::Random(format!(
            "BCryptGenRandom failed (NTSTATUS {:#x})",
            status.0 as u32
        )));
    }
    Ok(buffer)
}

fn key_from_bytes(bytes: &[u8]) -> Result<[u8; REQUEST_KEY_BYTES], CredentialError> {
    if bytes.len() != REQUEST_KEY_BYTES {
        return Err(CredentialError::InvalidKey(format!(
            "request key must be {REQUEST_KEY_BYTES} bytes, got {}",
            bytes.len()
        )));
    }
    let mut key = [0u8; REQUEST_KEY_BYTES];
    key.copy_from_slice(bytes);
    Ok(key)
}

/// File-backed HMAC key protected by a [`SecretProtector`].
pub struct RequestKeyStore {
    path: PathBuf,
    protector: Arc<dyn SecretProtector>,
    lock: Mutex<()>,
}

impl RequestKeyStore {
    pub fn dpapi(path: impl Into<PathBuf>) -> Self {
        Self::with_protector(path, Arc::new(DpapiProtector))
    }

    pub fn with_protector(path: impl Into<PathBuf>, protector: Arc<dyn SecretProtector>) -> Self {
        Self {
            path: path.into(),
            protector,
            lock: Mutex::new(()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn load_existing_locked(&self) -> Result<[u8; REQUEST_KEY_BYTES], CredentialError> {
        let bytes = fs::read(&self.path).map_err(|error| {
            CredentialError::KeyUnavailable(format!(
                "cannot read protected request key `{}`: {error}",
                self.path.display()
            ))
        })?;
        if !bytes.starts_with(KEY_FILE_MAGIC) {
            return Err(CredentialError::KeyUnavailable(
                "protected request key file has an unrecognized format".to_string(),
            ));
        }
        let plaintext = self.protector.unprotect(&bytes[KEY_FILE_MAGIC.len()..])?;
        key_from_bytes(&plaintext).map_err(|error| match error {
            CredentialError::InvalidKey(message) => CredentialError::KeyUnavailable(message),
            other => other,
        })
    }

    /// Load the existing key or atomically create a random protected key.
    /// A malformed or undecryptable existing file is an error — it is never
    /// silently replaced, so deduplication cannot be bypassed.
    pub fn load_or_create(&self) -> Result<[u8; REQUEST_KEY_BYTES], CredentialError> {
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.path.exists() {
            return self.load_existing_locked();
        }
        let key_bytes = random_bytes(REQUEST_KEY_BYTES)?;
        let key = key_from_bytes(&key_bytes)?;
        let protected = self.protector.protect(&key)?;
        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let mut file_bytes = Vec::with_capacity(KEY_FILE_MAGIC.len() + protected.len());
        file_bytes.extend_from_slice(KEY_FILE_MAGIC);
        file_bytes.extend_from_slice(&protected);
        let temp_path = self.path.with_extension(format!("tmp-{}", Uuid::new_v4()));
        let write_result = (|| -> Result<(), std::io::Error> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp_path)?;
            file.write_all(&file_bytes)?;
            file.sync_all()?;
            Ok(())
        })();
        if let Err(error) = write_result {
            let _ = fs::remove_file(&temp_path);
            return Err(CredentialError::Io(error.to_string()));
        }
        match fs::rename(&temp_path, &self.path) {
            Ok(()) => Ok(key),
            Err(error) => {
                let _ = fs::remove_file(&temp_path);
                if self.path.exists() {
                    // Another process created the key first: use it.
                    self.load_existing_locked()
                } else {
                    Err(CredentialError::Io(format!(
                        "cannot publish protected request key: {error}"
                    )))
                }
            }
        }
    }

    pub fn load_existing(&self) -> Result<[u8; REQUEST_KEY_BYTES], CredentialError> {
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.load_existing_locked()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use uuid::Uuid;

    struct TempDir {
        root: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "pm-credentials-{label}-{}",
                Uuid::new_v4()
            ));
            fs::create_dir_all(&root).unwrap();
            Self { root }
        }

        fn path(&self) -> &Path {
            &self.root
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    struct FailingProtector;

    impl SecretProtector for FailingProtector {
        fn protect(&self, _plaintext: &[u8]) -> Result<Vec<u8>, CredentialError> {
            Err(CredentialError::Protect("dpapi unavailable".into()))
        }

        fn unprotect(&self, _ciphertext: &[u8]) -> Result<Vec<u8>, CredentialError> {
            Err(CredentialError::Unprotect("dpapi unavailable".into()))
        }
    }

    #[test]
    fn dpapi_roundtrips_current_user_and_rejects_tampering() {
        let plaintext = b"request-dedup-key-material-0123456789";
        let ciphertext = dpapi_protect(plaintext).expect("dpapi protect");
        assert_ne!(ciphertext, plaintext);
        assert!(!ciphertext
            .windows(plaintext.len())
            .any(|window| window == plaintext));
        assert_eq!(dpapi_unprotect(&ciphertext).expect("dpapi unprotect"), plaintext);
        let mut tampered = ciphertext.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x55;
        assert!(dpapi_unprotect(&tampered).is_err());
        assert!(dpapi_unprotect(b"").is_err());
    }

    #[test]
    fn secret_purpose_roundtrips_and_does_not_cross_unprotect_with_request_entropy() {
        let secret = b"sk-test-provider-api-key-value";
        let protected = dpapi_protect_secret(secret).expect("protect secret");
        assert_ne!(protected, secret);
        assert!(!protected.windows(secret.len()).any(|window| window == secret));
        assert_eq!(dpapi_unprotect_secret(&protected).expect("unprotect secret"), secret);
        assert!(
            DpapiProtector.unprotect(&protected).is_err(),
            "request-dedup purpose must not unprotect a stored gateway secret"
        );
        let request_blob = dpapi_protect(secret).unwrap();
        assert!(
            DpapiSecretProtector.unprotect(&request_blob).is_err(),
            "secret-store purpose must not unprotect request-dedup material"
        );
        assert!(dpapi_unprotect_secret(b"").is_err());
    }

    #[test]
    fn random_bytes_are_nonzero_and_distinct() {
        let a = random_bytes(REQUEST_KEY_BYTES).unwrap();
        let b = random_bytes(REQUEST_KEY_BYTES).unwrap();
        assert_eq!(a.len(), REQUEST_KEY_BYTES);
        assert_ne!(a, vec![0u8; REQUEST_KEY_BYTES]);
        assert_ne!(a, b);
    }

    #[test]
    fn key_store_creates_persists_and_reloads_across_restart() {
        let dir = TempDir::new("key-store");
        let path = dir.path().join("request_dedup.key");
        let store = RequestKeyStore::dpapi(&path);
        let first = store.load_or_create().expect("create key");
        assert_eq!(first.len(), REQUEST_KEY_BYTES);
        assert!(path.exists());
        let raw_file = fs::read(&path).unwrap();
        assert!(!raw_file
            .windows(first.len())
            .any(|window| window == first));
        assert_eq!(&raw_file[..KEY_FILE_MAGIC.len()], KEY_FILE_MAGIC);

        let reopened = RequestKeyStore::dpapi(&path);
        assert_eq!(reopened.load_or_create().unwrap(), first);
        assert_eq!(reopened.load_existing().unwrap(), first);

        let other_path = dir.path().join("other.key");
        let other = RequestKeyStore::dpapi(&other_path)
            .load_or_create()
            .unwrap();
        assert_ne!(other, first);
    }

    #[test]
    fn corrupt_or_unreadable_key_file_is_unavailable_and_never_regenerated() {
        let dir = TempDir::new("key-corrupt");
        let path = dir.path().join("request_dedup.key");
        fs::write(&path, b"not-a-protected-key").unwrap();
        let store = RequestKeyStore::dpapi(&path);
        assert!(matches!(
            store.load_or_create(),
            Err(CredentialError::KeyUnavailable(_))
        ));
        assert_eq!(fs::read(&path).unwrap(), b"not-a-protected-key");

        let missing = dir.path().join("missing.key");
        assert!(matches!(
            RequestKeyStore::dpapi(&missing).load_existing(),
            Err(CredentialError::KeyUnavailable(_))
        ));
    }

    #[test]
    fn unavailable_protector_fails_closed_without_writing_a_key() {
        let dir = TempDir::new("key-fail");
        let path = dir.path().join("request_dedup.key");
        let store = RequestKeyStore::with_protector(&path, Arc::new(FailingProtector));
        assert!(matches!(
            store.load_or_create(),
            Err(CredentialError::Protect(_))
        ));
        assert!(!path.exists());

        // A valid file that can no longer be unprotected is refused, not
        // replaced by a fresh key.
        let good_path = dir.path().join("good.key");
        let created = RequestKeyStore::dpapi(&good_path).load_or_create().unwrap();
        let bytes_before = fs::read(&good_path).unwrap();
        let degraded = RequestKeyStore::with_protector(&good_path, Arc::new(FailingProtector));
        assert!(matches!(
            degraded.load_or_create(),
            Err(CredentialError::Unprotect(_))
        ));
        assert_eq!(fs::read(&good_path).unwrap(), bytes_before);
        assert_eq!(created.len(), REQUEST_KEY_BYTES);
    }
}
