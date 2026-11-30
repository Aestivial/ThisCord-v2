use crate::{
    identity::{atomic_write, protect, unprotect},
    model::{ApprovedFriend, ChatMessage, CommunityDefinition, ConversationId, PeerSummary},
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};

const MAX_HISTORY_TOTAL: usize = 2_000;
const MAX_HISTORY_PER_CONVERSATION: usize = 200;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalProfile {
    pub nickname: String,
    pub contacts: Vec<PeerSummary>,
    pub approved_friends: Vec<ApprovedFriend>,
    pub hosted_community: Option<CommunityDefinition>,
    pub history: Vec<ChatMessage>,
    pub output_volume: f32,
    pub input_threshold: f32,
    pub open_mic: bool,
    pub last_advertise: String,
    pub bind_port: u16,
}

impl Default for LocalProfile {
    fn default() -> Self {
        Self {
            nickname: String::new(),
            contacts: Vec::new(),
            approved_friends: Vec::new(),
            hosted_community: None,
            history: Vec::new(),
            output_volume: 1.0,
            input_threshold: 0.02,
            open_mic: false,
            last_advertise: String::new(),
            bind_port: 7462,
        }
    }
}

pub struct Storage {
    path: PathBuf,
    profile: Mutex<LocalProfile>,
}

impl Storage {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_owned();
        let profile = if path.exists() {
            let protected =
                fs::read(&path).with_context(|| format!("read profile {}", path.display()))?;
            let clear =
                unprotect(&protected).context("decrypt local profile with Windows DPAPI")?;
            serde_json::from_slice(&clear).context("decode local profile")?
        } else {
            LocalProfile::default()
        };
        Ok(Self {
            path,
            profile: Mutex::new(profile),
        })
    }

    pub fn profile(&self) -> LocalProfile {
        self.profile.lock().expect("profile mutex poisoned").clone()
    }

    pub fn save_profile(&self, mut profile: LocalProfile) -> Result<()> {
        trim_history(&mut profile.history);
        self.persist(&profile)?;
        *self.profile.lock().expect("profile mutex poisoned") = profile;
        Ok(())
    }

    pub fn set_nickname(&self, nickname: String) -> Result<()> {
        let mut profile = self.profile();
        profile.nickname = nickname;
        self.save_profile(profile)
    }

    pub fn upsert_contact(&self, contact: PeerSummary) -> Result<()> {
        let mut profile = self.profile();
        if let Some(existing) = profile.contacts.iter_mut().find(|p| p.id == contact.id) {
            *existing = contact;
        } else {
            profile.contacts.push(contact);
        }
        self.save_profile(profile)
    }

    pub fn append_message(&self, message: ChatMessage) -> Result<()> {
        let mut profile = self.profile();
        profile.history.push(message);
        trim_history(&mut profile.history);
        self.save_profile(profile)
    }

    pub fn history(&self, conversation: &ConversationId, limit: usize) -> Vec<ChatMessage> {
        let profile = self.profile.lock().expect("profile mutex poisoned");
        let mut messages: Vec<_> = profile
            .history
            .iter()
            .rev()
            .filter(|m| &m.conversation == conversation)
            .take(limit.min(MAX_HISTORY_PER_CONVERSATION))
            .cloned()
            .collect();
        messages.reverse();
        messages
    }

    fn persist(&self, profile: &LocalProfile) -> Result<()> {
        let clear = serde_json::to_vec(profile)?;
        let protected = protect(&clear).context("encrypt local profile with Windows DPAPI")?;
        atomic_write(&self.path, &protected)
    }
}

fn trim_history(history: &mut Vec<ChatMessage>) {
    if history.len() > MAX_HISTORY_TOTAL {
        history.drain(..history.len() - MAX_HISTORY_TOTAL);
    }
    let mut seen = std::collections::HashMap::<ConversationId, usize>::new();
    history.reverse();
    history.retain(|message| {
        let count = seen.entry(message.conversation.clone()).or_default();
        *count += 1;
        *count <= MAX_HISTORY_PER_CONVERSATION
    });
    history.reverse();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn protected_profile_update_replaces_existing_file_and_reloads_new_value() {
        let dir = tempfile::tempdir().expect("temporary profile directory");
        let path = dir.path().join("profile.bin");
        let storage = Storage::open(&path).expect("open new profile");

        storage
            .save_profile(LocalProfile {
                nickname: "QA Initial".into(),
                bind_port: 7462,
                ..LocalProfile::default()
            })
            .expect("save initial protected profile");
        storage
            .save_profile(LocalProfile {
                nickname: "QA Updated".into(),
                bind_port: 8462,
                ..LocalProfile::default()
            })
            .expect("replace existing protected profile");

        let reloaded = Storage::open(&path).expect("reload replaced protected profile");
        let profile = reloaded.profile();
        assert_eq!(profile.nickname, "QA Updated");
        assert_eq!(profile.bind_port, 8462);
        let ciphertext = fs::read(path).expect("read protected profile");
        assert!(
            !ciphertext
                .windows(b"QA Updated".len())
                .any(|part| part == b"QA Updated")
        );
    }
}
