use crate::model::PeerId;
use anyhow::{Context, Result, bail};
use rcgen::{CertificateParams, KeyPair, PKCS_ED25519};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
    sync::Arc,
};

#[derive(Clone)]
pub struct Identity {
    certificate_der: Arc<[u8]>,
    private_key_der: Arc<[u8]>,
    peer_id: PeerId,
}

#[derive(Serialize, Deserialize)]
struct StoredIdentity {
    certificate_der: Vec<u8>,
    private_key_der: Vec<u8>,
}

impl Identity {
    pub fn generate() -> Result<Self> {
        let key = KeyPair::generate_for(&PKCS_ED25519).context("generate Ed25519 key")?;
        let mut params = CertificateParams::new(vec!["thiscord.local".to_owned()])?;
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "ThisCord peer");
        let cert = params
            .self_signed(&key)
            .context("create self-signed certificate")?;
        Self::from_der(cert.der().to_vec(), key.serialize_der())
    }

    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let protected =
            fs::read(path).with_context(|| format!("read identity {}", path.display()))?;
        let clear = unprotect(&protected).context("decrypt identity with Windows DPAPI")?;
        let stored: StoredIdentity = serde_json::from_slice(&clear).context("decode identity")?;
        Self::from_der(stored.certificate_der, stored.private_key_der)
    }

    pub fn load_or_create(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if path.exists() {
            return Self::load(path);
        }
        let identity = Self::generate()?;
        identity.save(path)?;
        Ok(identity)
    }

    pub fn save(&self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        let stored = StoredIdentity {
            certificate_der: self.certificate_der.to_vec(),
            private_key_der: self.private_key_der.to_vec(),
        };
        let clear = serde_json::to_vec(&stored)?;
        let protected = protect(&clear).context("encrypt identity with Windows DPAPI")?;
        atomic_write(path, &protected)
    }

    pub fn peer_id(&self) -> &PeerId {
        &self.peer_id
    }
    pub fn certificate_sha256(&self) -> &str {
        &self.peer_id.0
    }
    pub fn certificate_der(&self) -> &[u8] {
        &self.certificate_der
    }
    pub(crate) fn private_key_der(&self) -> &[u8] {
        &self.private_key_der
    }

    fn from_der(certificate_der: Vec<u8>, private_key_der: Vec<u8>) -> Result<Self> {
        if certificate_der.is_empty() || private_key_der.is_empty() {
            bail!("identity is incomplete");
        }
        let peer_id = PeerId(hex::encode(Sha256::digest(&certificate_der)));
        Ok(Self {
            certificate_der: certificate_der.into(),
            private_key_der: private_key_der.into(),
            peer_id,
        })
    }
}

pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("identity path has no parent")?;
    fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .context("identity path has no filename")?;
    // Keep the staging file on the same volume as the protected target. A
    // unique name prevents a stale interrupted write from colliding with a
    // later save, while write-through replacement prevents Windows' existing
    // destination restriction from breaking profile updates.
    let tmp = parent.join(format!(".{name}.{}.tmp", uuid::Uuid::new_v4()));
    let write_result = (|| -> Result<()> {
        #[cfg(windows)]
        use std::os::windows::fs::OpenOptionsExt;

        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(windows)]
        {
            // Do not permit another process to observe or replace the DPAPI
            // ciphertext while this save is being staged.
            options.share_mode(0);
        }
        let mut file = options
            .open(&tmp)
            .with_context(|| format!("create protected staging file {}", tmp.display()))?;
        file.write_all(bytes)
            .with_context(|| format!("write {}", tmp.display()))?;
        file.sync_all()
            .with_context(|| format!("flush {}", tmp.display()))?;
        // MoveFileExW cannot replace a file while this staging handle remains
        // open with exclusive sharing, so close it only after the bytes reach
        // the filesystem.
        drop(file);
        replace_file(&tmp, path)
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write_result
}

#[cfg(windows)]
fn replace_file(tmp: &Path, path: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };

    let source: Vec<u16> = tmp.as_os_str().encode_wide().chain(Some(0)).collect();
    let destination: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let moved = unsafe {
        MoveFileExW(
            source.as_ptr(),
            destination.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if moved == 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("replace {}", path.display()));
    }
    Ok(())
}

#[cfg(not(windows))]
fn replace_file(tmp: &Path, path: &Path) -> Result<()> {
    fs::rename(tmp, path).with_context(|| format!("replace {}", path.display()))
}

#[cfg(windows)]
pub(crate) fn protect(clear: &[u8]) -> Result<Vec<u8>> {
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData},
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(clear.len())?,
        pbData: clear.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    let ok = unsafe {
        CryptProtectData(
            &input,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error()).context("CryptProtectData");
    }
    let result =
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec() };
    unsafe {
        LocalFree(output.pbData.cast());
    }
    Ok(result)
}

#[cfg(windows)]
pub(crate) fn unprotect(protected: &[u8]) -> Result<Vec<u8>> {
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptUnprotectData,
        },
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(protected.len())?,
        pbData: protected.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    let ok = unsafe {
        CryptUnprotectData(
            &input,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error()).context("CryptUnprotectData");
    }
    let result =
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec() };
    unsafe {
        LocalFree(output.pbData.cast());
    }
    Ok(result)
}

#[cfg(not(windows))]
pub(crate) fn protect(_: &[u8]) -> Result<Vec<u8>> {
    bail!("persistent identity requires Windows DPAPI")
}
#[cfg(not(windows))]
pub(crate) fn unprotect(_: &[u8]) -> Result<Vec<u8>> {
    bail!("persistent identity requires Windows DPAPI")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_id_is_certificate_hash() {
        let identity = Identity::generate().unwrap();
        assert_eq!(
            identity.peer_id().0,
            hex::encode(Sha256::digest(identity.certificate_der()))
        );
    }

    #[cfg(windows)]
    #[test]
    fn persisted_identity_is_stable_and_not_plaintext() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("identity.bin");
        let first = Identity::load_or_create(&path).unwrap();
        let raw = fs::read(&path).unwrap();
        assert!(
            !raw.windows(first.private_key_der().len())
                .any(|w| w == first.private_key_der())
        );
        let second = Identity::load_or_create(&path).unwrap();
        assert_eq!(first.peer_id(), second.peer_id());
    }
}
