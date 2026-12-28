//! Password vault backed by one authenticated, encrypted file.
//!
//! Every mutation holds a stable sidecar lock, reloads the latest ciphertext, and atomically
//! replaces the vault file. This keeps independent application processes from overwriting each
//! other's updates.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use argon2::{Algorithm, Argon2, Params, Version};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
use rand::RngCore;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use tempfile::Builder;
use zeroize::{Zeroize, Zeroizing};

const SETUP_REQUIRED: &str = "VAULT_SETUP_REQUIRED";
const LOCKED: &str = "VAULT_LOCKED";
const VAULT_FILE: &str = "vault.json";
const LOCK_FILE: &str = ".vault.lock";
const FORMAT_VERSION: u8 = 1;
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 24;
const KEY_LEN: usize = 32;
const MAX_VAULT_BYTES: u64 = 16 * 1024 * 1024;

// Fixed Argon2id parameters make the file format deterministic across crate upgrades. Changing
// these requires a new format version and an explicit migration.
const ARGON_MEMORY_KIB: u32 = 64 * 1024;
const ARGON_ITERATIONS: u32 = 3;
const ARGON_PARALLELISM: u32 = 1;

#[derive(Serialize, Deserialize)]
struct Envelope {
    version: u8,
    salt: String,
    nonce: String,
    ciphertext: String,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(transparent)]
struct Secrets(BTreeMap<String, String>);

impl Drop for Secrets {
    fn drop(&mut self) {
        for password in self.0.values_mut() {
            password.zeroize();
        }
    }
}

/// An encrypted password vault. The derived encryption key exists only while this value is
/// unlocked and is zeroized when replaced or dropped.
pub struct Vault {
    path: PathBuf,
    lock_path: PathBuf,
    key: Mutex<Option<UnlockedKey>>,
}

#[derive(Clone)]
struct UnlockedKey {
    salt: [u8; SALT_LEN],
    bytes: Zeroizing<[u8; KEY_LEN]>,
}

impl Vault {
    pub fn new(dir: &Path) -> Self {
        Self {
            path: dir.join(VAULT_FILE),
            lock_path: dir.join(LOCK_FILE),
            key: Mutex::new(None),
        }
    }

    /// Unlock an existing vault, or create an empty one when no vault file exists.
    ///
    /// Creation requires at least 12 Unicode characters. Existing data is never replaced when
    /// parsing, key derivation, or authentication fails.
    pub fn unlock(&self, master: String, create: bool) -> Result<(), String> {
        let master = Zeroizing::new(master);
        let _file_lock = self.exclusive_lock()?;

        if self.vault_exists()? {
            if create {
                return Err("Vault already exists. Cancel and retry to unlock it.".into());
            }
            self.secure_existing_file()?;
            let envelope = self.read_envelope()?;
            let salt = decode_array::<SALT_LEN>(&envelope.salt, "salt")?;
            let key = derive_key(master.as_bytes(), &salt)?;
            decrypt(&envelope, &key)?;
            self.replace_key(UnlockedKey { salt, bytes: key })
        } else {
            if !create {
                return Err("Vault is missing. Cancel and retry to set it up.".into());
            }
            if master.chars().count() < 12 {
                return Err("master password must be at least 12 characters".into());
            }

            let mut salt = [0_u8; SALT_LEN];
            OsRng.fill_bytes(&mut salt);
            let key = derive_key(master.as_bytes(), &salt)?;
            let envelope = encrypt(&Secrets::default(), &key, &salt)?;
            self.write_envelope(&envelope)?;
            self.replace_key(UnlockedKey { salt, bytes: key })
        }
    }

    /// Forget every saved password, for a lost master password. The encrypted file is moved
    /// aside, not deleted, in case the master password turns up later.
    pub fn reset(&self) -> Result<(), String> {
        let _file_lock = self.exclusive_lock()?;
        if self.vault_exists()? {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|e| e.to_string())?
                .as_millis();
            std::fs::rename(&self.path, self.path.with_file_name(format!("vault-old-{now}.json")))
                .map_err(|e| format!("could not reset vault: {e}"))?;
        }
        *self
            .key
            .lock()
            .map_err(|_| "vault state is unavailable".to_string())? = None;
        Ok(())
    }

    /// Without a vault file nothing is saved, so there is nothing to unlock either.
    pub fn get(&self, id: &str) -> Result<Option<String>, String> {
        let _file_lock = self.exclusive_lock()?;
        if !self.vault_exists()? {
            return Ok(None);
        }
        let (envelope, key) = self.unlocked_envelope()?;
        let secrets = decrypt(&envelope, &key.bytes)?;
        Ok(secrets.0.get(id).cloned())
    }

    pub fn set(&self, id: &str, pw: &str) -> Result<(), String> {
        let _file_lock = self.exclusive_lock()?;
        let (envelope, key) = self.unlocked_envelope()?;
        let mut secrets = decrypt(&envelope, &key.bytes)?;
        if let Some(mut old) = secrets.0.insert(id.to_owned(), pw.to_owned()) {
            old.zeroize();
        }
        self.write_envelope(&encrypt(&secrets, &key.bytes, &key.salt)?)
    }

    pub fn remove(&self, id: &str) -> Result<(), String> {
        let _file_lock = self.exclusive_lock()?;
        if !self.vault_exists()? {
            return Ok(());
        }
        let (envelope, key) = self.unlocked_envelope()?;
        let mut secrets = decrypt(&envelope, &key.bytes)?;
        let Some(mut removed) = secrets.0.remove(id) else {
            return Ok(());
        };
        removed.zeroize();
        self.write_envelope(&encrypt(&secrets, &key.bytes, &key.salt)?)
    }

    fn exclusive_lock(&self) -> Result<File, String> {
        let dir = self
            .path
            .parent()
            .ok_or_else(|| "vault path has no parent directory".to_string())?;
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("could not create vault directory: {e}"))?;

        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options
            .open(&self.lock_path)
            .map_err(|e| format!("could not open vault lock: {e}"))?;
        set_owner_only(&file)?;
        fs2::FileExt::lock_exclusive(&file).map_err(|e| format!("could not lock vault: {e}"))?;
        Ok(file)
    }

    fn unlocked_envelope(&self) -> Result<(Envelope, UnlockedKey), String> {
        if !self.vault_exists()? {
            return Err(SETUP_REQUIRED.into());
        }
        self.secure_existing_file()?;
        let mut current = self.key.lock().map_err(|_| "vault state is unavailable".to_string())?;
        let key = current.as_ref().ok_or_else(|| LOCKED.to_string())?;
        let envelope = self.read_envelope()?;
        // A reset in another process creates a new salt, even for the same master password.
        if decode_array::<SALT_LEN>(&envelope.salt, "salt")? != key.salt {
            *current = None;
            return Err(LOCKED.into());
        }
        Ok((envelope, key.clone()))
    }

    fn vault_exists(&self) -> Result<bool, String> {
        self.path
            .try_exists()
            .map_err(|e| format!("could not inspect vault: {e}"))
    }

    fn secure_existing_file(&self) -> Result<(), String> {
        let file = OpenOptions::new()
            .read(true)
            .open(&self.path)
            .map_err(|e| format!("could not open vault: {e}"))?;
        set_owner_only(&file)
    }

    fn replace_key(&self, key: UnlockedKey) -> Result<(), String> {
        let mut current = self
            .key
            .lock()
            .map_err(|_| "vault state is unavailable".to_string())?;
        *current = Some(key);
        Ok(())
    }

    fn read_envelope(&self) -> Result<Envelope, String> {
        let metadata = std::fs::metadata(&self.path)
            .map_err(|e| format!("could not inspect vault file: {e}"))?;
        if metadata.len() > MAX_VAULT_BYTES {
            return Err("vault file is too large".into());
        }
        let bytes = std::fs::read(&self.path).map_err(|e| format!("could not read vault: {e}"))?;
        let envelope: Envelope =
            serde_json::from_slice(&bytes).map_err(|e| format!("vault file is damaged: {e}"))?;
        if envelope.version != FORMAT_VERSION {
            return Err(format!("unsupported vault version {}", envelope.version));
        }
        Ok(envelope)
    }

    fn write_envelope(&self, envelope: &Envelope) -> Result<(), String> {
        let parent = self
            .path
            .parent()
            .ok_or_else(|| "vault path has no parent directory".to_string())?;
        let mut bytes =
            serde_json::to_vec(envelope).map_err(|e| format!("could not encode vault: {e}"))?;
        bytes.push(b'\n');
        if bytes.len() as u64 > MAX_VAULT_BYTES {
            return Err("vault file is too large".into());
        }

        let mut temp = Builder::new()
            .prefix(".vault-")
            .tempfile_in(parent)
            .map_err(|e| format!("could not create temporary vault: {e}"))?;
        set_owner_only(temp.as_file())?;
        temp.write_all(&bytes)
            .map_err(|e| format!("could not write temporary vault: {e}"))?;
        temp.as_file()
            .sync_all()
            .map_err(|e| format!("could not sync temporary vault: {e}"))?;
        temp.persist(&self.path)
            .map_err(|e| format!("could not replace vault: {}", e.error))?;
        sync_parent(parent)?;
        Ok(())
    }
}

fn derive_key(master: &[u8], salt: &[u8; SALT_LEN]) -> Result<Zeroizing<[u8; KEY_LEN]>, String> {
    let params = Params::new(
        ARGON_MEMORY_KIB,
        ARGON_ITERATIONS,
        ARGON_PARALLELISM,
        Some(KEY_LEN),
    )
    .map_err(|e| format!("invalid vault KDF parameters: {e}"))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = Zeroizing::new([0_u8; KEY_LEN]);
    argon2
        .hash_password_into(master, salt, key.as_mut())
        .map_err(|e| format!("could not derive vault key: {e}"))?;
    Ok(key)
}

fn encrypt(
    secrets: &Secrets,
    key: &[u8; KEY_LEN],
    salt: &[u8; SALT_LEN],
) -> Result<Envelope, String> {
    let plaintext = Zeroizing::new(
        serde_json::to_vec(secrets).map_err(|e| format!("could not encode vault contents: {e}"))?,
    );
    let mut nonce = [0_u8; NONCE_LEN];
    OsRng.fill_bytes(&mut nonce);
    let cipher = XChaCha20Poly1305::new(Key::from_slice(key));
    let ciphertext = cipher
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: plaintext.as_slice(),
                aad: associated_data(salt).as_slice(),
            },
        )
        .map_err(|_| "could not encrypt vault".to_string())?;
    Ok(Envelope {
        version: FORMAT_VERSION,
        salt: BASE64.encode(salt),
        nonce: BASE64.encode(nonce),
        ciphertext: BASE64.encode(ciphertext),
    })
}

fn decrypt(envelope: &Envelope, key: &[u8; KEY_LEN]) -> Result<Secrets, String> {
    let salt = decode_array::<SALT_LEN>(&envelope.salt, "salt")?;
    let nonce = decode_array::<NONCE_LEN>(&envelope.nonce, "nonce")?;
    let ciphertext = BASE64
        .decode(&envelope.ciphertext)
        .map_err(|_| "vault file has invalid ciphertext".to_string())?;
    let cipher = XChaCha20Poly1305::new(Key::from_slice(key));
    let plaintext = Zeroizing::new(
        cipher
            .decrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: ciphertext.as_slice(),
                    aad: associated_data(&salt).as_slice(),
                },
            )
            .map_err(|_| "invalid master password or vault is damaged".to_string())?,
    );
    serde_json::from_slice(&plaintext).map_err(|e| format!("vault contents are damaged: {e}"))
}

fn associated_data(salt: &[u8; SALT_LEN]) -> Vec<u8> {
    let mut aad = b"db-craft-vault\0v1\0".to_vec();
    aad.extend_from_slice(salt);
    aad
}

fn decode_array<const N: usize>(encoded: &str, field: &str) -> Result<[u8; N], String> {
    let bytes = BASE64
        .decode(encoded)
        .map_err(|_| format!("vault file has invalid {field}"))?;
    bytes
        .try_into()
        .map_err(|_| format!("vault file has invalid {field} length"))
}

#[cfg(unix)]
fn set_owner_only(file: &File) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("could not secure vault file: {e}"))
}

#[cfg(not(unix))]
fn set_owner_only(_file: &File) -> Result<(), String> {
    Ok(())
}

#[cfg(unix)]
fn sync_parent(parent: &Path) -> Result<(), String> {
    File::open(parent)
        .and_then(|dir| dir.sync_all())
        .map_err(|e| format!("could not sync vault directory: {e}"))
}

#[cfg(not(unix))]
fn sync_parent(_parent: &Path) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    const MASTER: &str = "correct horse battery staple";

    #[test]
    fn locked_operations_have_stable_errors() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::new(dir.path());
        assert_eq!(vault.get("db").unwrap(), None);
        assert_eq!(vault.set("db", "secret").unwrap_err(), SETUP_REQUIRED);
        vault.remove("db").unwrap();
        assert!(!vault.path.exists());

        vault.unlock(MASTER.into(), true).unwrap();
        let restarted = Vault::new(dir.path());
        assert_eq!(restarted.get("db").unwrap_err(), LOCKED);
        assert_eq!(restarted.set("db", "secret").unwrap_err(), LOCKED);
        assert_eq!(restarted.remove("db").unwrap_err(), LOCKED);
    }

    #[test]
    fn creation_requires_twelve_characters() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::new(dir.path());
        assert!(vault.unlock("too short".into(), true).is_err());
        assert!(!vault.path.exists());
    }

    #[test]
    fn survives_restart_and_removal() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::new(dir.path());
        vault.unlock(MASTER.into(), true).unwrap();
        vault.set("primary", "s3cret").unwrap();
        drop(vault);

        let restarted = Vault::new(dir.path());
        restarted.unlock(MASTER.into(), false).unwrap();
        assert_eq!(restarted.get("primary").unwrap().as_deref(), Some("s3cret"));
        restarted.remove("primary").unwrap();
        restarted.remove("primary").unwrap();
        assert_eq!(restarted.get("primary").unwrap(), None);
    }

    #[test]
    fn wrong_password_never_changes_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::new(dir.path());
        vault.unlock(MASTER.into(), true).unwrap();
        vault.set("primary", "s3cret").unwrap();
        let before = std::fs::read(&vault.path).unwrap();

        let restarted = Vault::new(dir.path());
        assert!(
            restarted
                .unlock("this password is definitely wrong".into(), false)
                .is_err()
        );
        assert_eq!(std::fs::read(&vault.path).unwrap(), before);
        assert_eq!(restarted.get("primary").unwrap_err(), LOCKED);
    }

    #[test]
    fn reset_starts_over_and_keeps_the_old_file() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::new(dir.path());
        vault.unlock(MASTER.into(), true).unwrap();
        vault.set("primary", "s3cret").unwrap();
        let before = std::fs::read(&vault.path).unwrap();

        vault.reset().unwrap();
        assert_eq!(vault.get("primary").unwrap(), None);
        assert_eq!(vault.set("primary", "x").unwrap_err(), SETUP_REQUIRED);
        let old = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.file_name().unwrap().to_string_lossy().starts_with("vault-old-"))
            .unwrap();
        assert_eq!(std::fs::read(old).unwrap(), before);

        vault.unlock("a different master password".into(), true).unwrap();
        assert_eq!(vault.get("primary").unwrap(), None);
    }

    #[test]
    fn reset_elsewhere_requires_unlock_before_read_write_or_delete() {
        let dir = tempfile::tempdir().unwrap();
        let first = Vault::new(dir.path());
        let other = Vault::new(dir.path());
        first.unlock(MASTER.into(), true).unwrap();
        other.reset().unwrap();
        other.unlock("new master password".into(), true).unwrap();
        other.set("db", "saved").unwrap();

        assert_eq!(first.get("db").unwrap_err(), LOCKED);
        assert_eq!(first.set("db", "overwrite").unwrap_err(), LOCKED);
        assert_eq!(first.remove("db").unwrap_err(), LOCKED);
        first.unlock("new master password".into(), false).unwrap();
        assert_eq!(first.get("db").unwrap().as_deref(), Some("saved"));
    }

    #[test]
    fn tampering_is_detected_without_resetting_the_vault() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::new(dir.path());
        vault.unlock(MASTER.into(), true).unwrap();
        vault.set("primary", "s3cret").unwrap();

        let mut envelope: Envelope =
            serde_json::from_slice(&std::fs::read(&vault.path).unwrap()).unwrap();
        let mut ciphertext = BASE64.decode(&envelope.ciphertext).unwrap();
        ciphertext[0] ^= 1;
        envelope.ciphertext = BASE64.encode(ciphertext);
        let tampered = serde_json::to_vec(&envelope).unwrap();
        std::fs::write(&vault.path, &tampered).unwrap();

        let restarted = Vault::new(dir.path());
        assert!(restarted.unlock(MASTER.into(), false).is_err());
        assert_eq!(std::fs::read(&vault.path).unwrap(), tampered);
    }

    #[test]
    fn persisted_files_are_owner_only_and_contain_no_plaintext() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::new(dir.path());
        let master = "master password only used for this test";
        let password = "synthetic_password_for_plaintext_check";
        vault.unlock(master.into(), true).unwrap();
        vault.set("synthetic-profile", password).unwrap();

        let bytes = std::fs::read(&vault.path).unwrap();
        assert!(
            !bytes
                .windows(master.len())
                .any(|window| window == master.as_bytes())
        );
        assert!(
            !bytes
                .windows(password.len())
                .any(|window| window == password.as_bytes())
        );
        assert!(
            !bytes
                .windows("synthetic-profile".len())
                .any(|window| window == b"synthetic-profile")
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&vault.path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(
                std::fs::metadata(&vault.lock_path)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn separate_processes_merge_updates_instead_of_overwriting() {
        let dir = tempfile::tempdir().unwrap();
        let seed = Vault::new(dir.path());
        seed.unlock(MASTER.into(), true).unwrap();
        drop(seed);

        let executable = std::env::current_exe().unwrap();
        let mut children: Vec<_> = (0..2)
            .map(|worker| {
                Command::new(&executable)
                    .arg("--exact")
                    .arg("vault::tests::multiprocess_worker")
                    .arg("--nocapture")
                    .env("DB_CRAFT_VAULT_TEST_DIR", dir.path())
                    .env("DB_CRAFT_VAULT_TEST_WORKER", worker.to_string())
                    .spawn()
                    .unwrap()
            })
            .collect();
        for child in &mut children {
            assert!(child.wait().unwrap().success());
        }

        let restarted = Vault::new(dir.path());
        restarted.unlock(MASTER.into(), false).unwrap();
        for worker in 0..2 {
            for index in 0..10 {
                assert_eq!(
                    restarted.get(&format!("{worker}-{index}")).unwrap(),
                    Some(format!("secret-{worker}-{index}"))
                );
            }
        }
    }

    #[test]
    fn multiprocess_worker() {
        let Some(path) = std::env::var_os("DB_CRAFT_VAULT_TEST_DIR") else {
            return;
        };
        let worker = std::env::var("DB_CRAFT_VAULT_TEST_WORKER").unwrap();
        let vault = Vault::new(Path::new(&path));
        vault.unlock(MASTER.into(), false).unwrap();
        for index in 0..10 {
            vault
                .set(
                    &format!("{worker}-{index}"),
                    &format!("secret-{worker}-{index}"),
                )
                .unwrap();
        }
    }
}
