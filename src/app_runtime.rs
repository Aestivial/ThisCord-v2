use crate::audio::{AudioEngine, AudioStatus};
use crate::model::{
    ApprovedFriend, ChatMessage, ConversationId, MessageId, NetworkCommand, NetworkEvent, PeerId,
    parse_reachable_endpoint,
};
use crate::{Identity, LocalProfile, Network, NetworkConfig, NetworkHandle, Storage};
use anyhow::{Context, Result, bail};
use std::collections::{HashMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::net::{Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc as std_mpsc;
use std::thread;
use std::time::Duration;
use tokio::sync::{mpsc, watch};

const CONTROL_CAPACITY: usize = 128;
const EVENT_CAPACITY: usize = 512;
const MAX_PENDING_MESSAGES: usize = 256;
const MAX_HISTORY_TOTAL: usize = 2_000;
const MAX_HISTORY_PER_CONVERSATION: usize = 200;
type WakeUi = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone, Debug)]
pub struct UserSettings {
    pub nickname: String,
    pub output_volume: f32,
    pub input_threshold: f32,
    pub open_mic: bool,
}

impl Default for UserSettings {
    fn default() -> Self {
        Self {
            nickname: String::new(),
            output_volume: 1.0,
            input_threshold: 0.02,
            open_mic: false,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct InitialState {
    pub nickname: Option<String>,
    pub peer_id: Option<PeerId>,
    pub settings: Option<UserSettings>,
    pub contacts: Vec<crate::model::PeerSummary>,
    pub communities: Vec<crate::model::CommunitySnapshot>,
    pub messages: HashMap<ConversationId, VecDeque<ChatMessage>>,
    pub advertise: String,
    pub bind_port: u16,
}

#[derive(Clone, Debug)]
pub enum RuntimeEvent {
    Network(NetworkEvent),
    ProfileReady {
        nickname: String,
        peer_id: PeerId,
        settings: UserSettings,
    },
    AudioReady(AudioStatus),
    AudioUnavailable(String),
    Error(String),
}

enum RuntimeControl {
    CreateProfile(String),
    Network(NetworkCommand),
    ReconnectFriend(PeerId),
    SetMuted(bool),
    SetDeafened(bool),
    UpdateSettings(UserSettings),
    SaveConnection { advertise: String, bind_port: u16 },
}

struct RuntimeLoopChannels {
    controls: mpsc::Receiver<RuntimeControl>,
    shutdown: watch::Receiver<bool>,
    events: std_mpsc::SyncSender<RuntimeEvent>,
    repaint: WakeUi,
}

/// Holds an exclusive OS handle for one identity directory. Windows releases
/// this automatically after a crash, so a stale marker cannot strand a profile.
struct DataDirLock {
    _file: File,
    #[cfg(not(windows))]
    path: PathBuf,
}

impl DataDirLock {
    fn acquire(data_dir: &Path) -> Result<Self> {
        fs::create_dir_all(data_dir)
            .with_context(|| format!("create data directory {}", data_dir.display()))?;
        let path = data_dir.join("thiscord.lock");
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .share_mode(0)
                .open(&path)
                .with_context(|| {
                    format!(
                        "ThisCord is already using {}. Close the other instance first",
                        data_dir.display()
                    )
                })?;
            Ok(Self { _file: file })
        }
        #[cfg(not(windows))]
        {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&path)
                .with_context(|| {
                    format!(
                        "ThisCord is already using {}. Close the other instance first",
                        data_dir.display()
                    )
                })?;
            Ok(Self { _file: file, path })
        }
    }
}

#[cfg(not(windows))]
impl Drop for DataDirLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

pub struct AppRuntime {
    controls: Option<mpsc::Sender<RuntimeControl>>,
    shutdown: watch::Sender<bool>,
    events: std_mpsc::Receiver<RuntimeEvent>,
    initial: InitialState,
    worker: Option<thread::JoinHandle<()>>,
    _data_lock: DataDirLock,
}

impl AppRuntime {
    #[cfg(feature = "desktop")]
    pub fn start(data_dir: PathBuf, repaint: eframe::egui::Context) -> Result<Self> {
        Self::start_with_bind_port(data_dir, repaint, None)
    }

    #[cfg(feature = "desktop")]
    pub fn start_with_bind_port(
        data_dir: PathBuf,
        repaint: eframe::egui::Context,
        bind_port: Option<u16>,
    ) -> Result<Self> {
        Self::start_inner(
            data_dir,
            bind_port,
            Arc::new(move || repaint.request_repaint()),
        )
    }

    pub fn start_terminal(data_dir: PathBuf, bind_port: Option<u16>) -> Result<Self> {
        Self::start_inner(data_dir, bind_port, Arc::new(|| {}))
    }

    fn start_inner(data_dir: PathBuf, bind_port: Option<u16>, repaint: WakeUi) -> Result<Self> {
        let data_lock = DataDirLock::acquire(&data_dir)?;
        let storage = Storage::open(data_dir.join("profile.bin"))?;
        let mut profile = storage.profile();
        if let Some(port) = bind_port {
            profile.bind_port = port;
        }
        let identity_path = data_dir.join("identity.bin");
        let identity = if profile.nickname.trim().is_empty() {
            if identity_path.exists() {
                Some(Identity::load(&identity_path).context(
                    "an identity exists without a completed profile; refusing to replace it",
                )?)
            } else {
                None
            }
        } else {
            if !identity_path.exists() {
                bail!(
                    "identity.bin is missing from {}. Restore it with profile.bin; a replacement would change your identity",
                    data_dir.display()
                );
            }
            Some(
                Identity::load(&identity_path)
                    .context("load the existing identity; refusing to generate a replacement")?,
            )
        };
        let initial = initial_state(
            &profile,
            identity.as_ref().map(|value| value.peer_id().clone()),
        );
        let (control_tx, control_rx) = mpsc::channel(CONTROL_CAPACITY);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (event_tx, event_rx) = std_mpsc::sync_channel(EVENT_CAPACITY);
        let worker = thread::Builder::new()
            .name("thiscord-runtime".into())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_multi_thread()
                    .enable_all()
                    .worker_threads(2)
                    .thread_name("thiscord-net")
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        send_ui(
                            &event_tx,
                            &repaint,
                            RuntimeEvent::Error(format!("start network runtime: {error}")),
                        );
                        return;
                    }
                };
                runtime.block_on(runtime_loop(
                    storage,
                    profile,
                    identity_path,
                    identity,
                    RuntimeLoopChannels {
                        controls: control_rx,
                        shutdown: shutdown_rx,
                        events: event_tx,
                        repaint,
                    },
                ));
            })
            .context("start application runtime")?;
        Ok(Self {
            controls: Some(control_tx),
            shutdown: shutdown_tx,
            events: event_rx,
            initial,
            worker: Some(worker),
            _data_lock: data_lock,
        })
    }

    pub fn initial_state(&self) -> InitialState {
        self.initial.clone()
    }
    pub fn try_recv(&self) -> Option<RuntimeEvent> {
        self.events.try_recv().ok()
    }
    pub fn create_profile(&self, nickname: String) -> std::result::Result<(), String> {
        self.try_control(RuntimeControl::CreateProfile(nickname))
    }
    pub fn send(&self, command: NetworkCommand) -> std::result::Result<(), String> {
        self.try_control(RuntimeControl::Network(command))
    }
    pub fn reconnect_friend(&self, peer: PeerId) -> std::result::Result<(), String> {
        self.try_control(RuntimeControl::ReconnectFriend(peer))
    }
    pub fn set_muted(&self, value: bool) -> std::result::Result<(), String> {
        self.try_control(RuntimeControl::SetMuted(value))
    }
    pub fn set_deafened(&self, value: bool) -> std::result::Result<(), String> {
        self.try_control(RuntimeControl::SetDeafened(value))
    }
    pub fn update_settings(&self, settings: UserSettings) -> std::result::Result<(), String> {
        self.try_control(RuntimeControl::UpdateSettings(settings))
    }

    pub fn save_connection(
        &self,
        advertise: String,
        bind_port: String,
    ) -> std::result::Result<(), String> {
        let bind_port = bind_port
            .parse::<u16>()
            .ok()
            .filter(|port| *port != 0)
            .ok_or_else(|| "Bind port must be between 1 and 65535".to_owned())?;
        validate_advertise(&advertise)?;
        self.try_control(RuntimeControl::SaveConnection {
            advertise: advertise.trim().to_owned(),
            bind_port,
        })
    }

    fn try_control(&self, control: RuntimeControl) -> std::result::Result<(), String> {
        self.controls
            .as_ref()
            .ok_or_else(|| "ThisCord is shutting down.".to_owned())?
            .try_send(control)
            .map_err(|_| "ThisCord is busy. Try again in a moment.".into())
    }

    pub fn shutdown(&mut self) {
        // A watch signal wakes the worker even if its command queue is full or
        // it is waiting on a network event. Dropping the command sender then
        // prevents new work from extending shutdown.
        let _ = self.shutdown.send(true);
        self.controls.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for AppRuntime {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn initial_state(profile: &LocalProfile, peer_id: Option<PeerId>) -> InitialState {
    let mut messages = HashMap::<ConversationId, VecDeque<ChatMessage>>::new();
    for message in &profile.history {
        messages
            .entry(message.conversation.clone())
            .or_default()
            .push_back(message.clone());
    }
    let communities = profile
        .hosted_community
        .iter()
        .map(|community| crate::model::CommunitySnapshot {
            id: community.id.clone(),
            name: community.name.clone(),
            owner: peer_id.clone().unwrap_or_else(|| PeerId(String::new())),
            channels: community.channels.clone(),
            members: peer_id
                .clone()
                .map(|id| {
                    vec![crate::model::PeerSummary {
                        id,
                        name: profile.nickname.clone(),
                        online: true,
                    }]
                })
                .unwrap_or_default(),
        })
        .collect();
    InitialState {
        nickname: (!profile.nickname.trim().is_empty()).then(|| profile.nickname.clone()),
        peer_id,
        settings: Some(settings_from(profile)),
        contacts: profile.contacts.clone(),
        communities,
        messages,
        advertise: profile.last_advertise.clone(),
        bind_port: profile.bind_port,
    }
}

async fn runtime_loop(
    storage: Storage,
    mut profile: LocalProfile,
    identity_path: PathBuf,
    mut identity: Option<Identity>,
    RuntimeLoopChannels {
        mut controls,
        mut shutdown,
        events,
        repaint,
    }: RuntimeLoopChannels,
) {
    let mut network =
        identity
            .clone()
            .and_then(|identity| match spawn_network(identity, &profile) {
                Ok(handle) => Some(handle),
                Err(error) => {
                    send_ui(
                        &events,
                        &repaint,
                        RuntimeEvent::Error(format!("start peer network: {error:#}")),
                    );
                    None
                }
            });
    let mut audio: Option<AudioEngine> = None;
    let mut active_voice: Option<ConversationId> = None;
    let mut pending_voice_join: Option<ConversationId> = None;
    let mut pending_outgoing = HashMap::<MessageId, ChatMessage>::new();
    let mut voice_ticks = tokio::time::interval(Duration::from_millis(5));
    voice_ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    if let Some(handle) = network.as_ref() {
        configure_endpoint(handle, &profile).await;
    }

    loop {
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    break;
                }
            }
            control = controls.recv() => {
                let Some(control) = control else { break };
                match control {
                    RuntimeControl::CreateProfile(nickname) => {
                        let nickname = nickname.trim();
                        if nickname.is_empty() || nickname.chars().count() > 48 {
                            send_ui(&events, &repaint, RuntimeEvent::Error("Display name must contain 1 to 48 characters".into()));
                            continue;
                        }
                        match Identity::load_or_create(&identity_path) {
                            Ok(created) => {
                                profile.nickname = nickname.to_owned();
                                if let Err(error) = storage.save_profile(profile.clone()) {
                                    send_ui(&events, &repaint, RuntimeEvent::Error(format!("save protected profile: {error:#}")));
                                    continue;
                                }
                                identity = Some(created.clone());
                                match spawn_network(created.clone(), &profile) {
                                    Ok(handle) => {
                                        configure_endpoint(&handle, &profile).await;
                                        network = Some(handle);
                                        send_ui(&events, &repaint, RuntimeEvent::ProfileReady { nickname: profile.nickname.clone(), peer_id: created.peer_id().clone(), settings: settings_from(&profile) });
                                    }
                                    Err(error) => send_ui(&events, &repaint, RuntimeEvent::Error(format!("start peer network: {error:#}"))),
                                }
                            }
                            Err(error) => send_ui(&events, &repaint, RuntimeEvent::Error(format!("create protected identity: {error:#}"))),
                        }
                    }
                    RuntimeControl::Network(command) => {
                        // Keep only a cloned sender across the await below. Some commands
                        // also need to drain the mutable voice receiver before they are sent.
                        let Some(commands) = network.as_ref().map(|handle| handle.commands.clone()) else {
                            send_ui(&events, &repaint, RuntimeEvent::Error("Create your identity before connecting".into()));
                            continue;
                        };
                        match &command {
                            NetworkCommand::JoinVoice { conversation } if active_voice.as_ref() != Some(conversation) => {
                                pending_voice_join = Some(conversation.clone());
                            }
                            NetworkCommand::LeaveVoice | NetworkCommand::Disconnect => {
                                pending_voice_join = None;
                                active_voice = None;
                                stop_audio(&mut audio);
                                if let Some(handle) = network.as_mut() { drain_voice(handle); }
                            }
                            NetworkCommand::SendMessage { message_id, conversation, text } => {
                                if pending_outgoing.len() >= MAX_PENDING_MESSAGES {
                                    send_ui(&events, &repaint, RuntimeEvent::Network(NetworkEvent::MessageFailed { message_id: message_id.clone(), reason: "Too many messages are awaiting delivery".into() }));
                                    continue;
                                }
                                if let Some(identity) = &identity {
                                    pending_outgoing.insert(message_id.clone(), ChatMessage {
                                        id: message_id.clone(), conversation: conversation.clone(), sender: identity.peer_id().clone(),
                                        sender_name: profile.nickname.clone(), text: text.clone(), timestamp_ms: now_ms(),
                                    });
                                }
                            }
                            _ => {}
                        }
                        if commands.send(command).await.is_err() {
                            send_ui(&events, &repaint, RuntimeEvent::Error("Peer network stopped".into()));
                        }
                    }
                    RuntimeControl::ReconnectFriend(peer) => {
                        let approved = profile.approved_friends.iter().find(|friend| friend.peer == peer).cloned();
                        match (network.as_ref(), approved) {
                            (Some(handle), Some(friend)) => {
                                if handle.commands.send(NetworkCommand::ReconnectFriend { friend, nickname: profile.nickname.clone() }).await.is_err() {
                                    send_ui(&events, &repaint, RuntimeEvent::Error("Peer network stopped".into()));
                                }
                            }
                            (_, None) => send_ui(&events, &repaint, RuntimeEvent::Error("No approved reconnect record exists for this friend".into())),
                            (None, _) => send_ui(&events, &repaint, RuntimeEvent::Error("Peer network is not running".into())),
                        }
                    }
                    RuntimeControl::SetMuted(value) => {
                        if let Some(engine) = &audio { engine.set_muted(value); }
                        if let Some(handle) = network.as_ref()
                            && handle.commands.send(NetworkCommand::SetMuted(value)).await.is_err() {
                            send_ui(&events, &repaint, RuntimeEvent::Error("Could not update microphone state".into()));
                        }
                    }
                    RuntimeControl::SetDeafened(value) => {
                        if let Some(engine) = &audio {
                            engine.set_deafened(value);
                            if value { engine.flush(); }
                        }
                        if let Some(handle) = network.as_ref()
                            && handle.commands.send(NetworkCommand::SetDeafened(value)).await.is_err() {
                            send_ui(&events, &repaint, RuntimeEvent::Error("Could not update listening state".into()));
                        }
                        if value && let Some(handle) = network.as_mut() { drain_voice(handle); }
                    }
                    RuntimeControl::UpdateSettings(settings) => {
                        let nickname = settings.nickname.trim();
                        if nickname.is_empty() || nickname.chars().count() > 48 {
                            send_ui(&events, &repaint, RuntimeEvent::Error("Display name must contain 1 to 48 characters".into()));
                            continue;
                        }
                        let nickname_changed = profile.nickname != nickname;
                        profile.nickname = nickname.to_owned();
                        profile.output_volume = settings.output_volume.clamp(0.0, 1.5);
                        profile.input_threshold = settings.input_threshold.clamp(0.001, 0.15);
                        profile.open_mic = settings.open_mic;
                        if let Some(engine) = &audio {
                            engine.set_output_volume(profile.output_volume);
                            engine.set_input_threshold(profile.input_threshold);
                            engine.set_open_mic(profile.open_mic);
                        }
                        if let Err(error) = storage.save_profile(profile.clone()) {
                            send_ui(&events, &repaint, RuntimeEvent::Error(format!("save settings: {error:#}")));
                        }
                        if nickname_changed && let Some(handle) = network.as_ref() {
                            let _ = handle.commands.send(NetworkCommand::SetNickname(profile.nickname.clone())).await;
                        }
                    }
                    RuntimeControl::SaveConnection { advertise, bind_port } => {
                        // A Disconnect closes the QUIC endpoint. Saving the existing
                        // settings is the explicit action that creates a fresh listener.
                        let rebind = profile.bind_port != bind_port || network.is_none();
                        profile.last_advertise = advertise;
                        profile.bind_port = bind_port;
                        if let Err(error) = storage.save_profile(profile.clone()) {
                            send_ui(&events, &repaint, RuntimeEvent::Error(format!("save connection settings: {error:#}")));
                            continue;
                        }
                        if rebind {
                            pending_voice_join = None;
                            if active_voice.take().is_some() {
                                send_ui(&events, &repaint, RuntimeEvent::Network(NetworkEvent::VoiceStateChanged {
                                    conversation: None,
                                    participants: Vec::new(),
                                }));
                            }
                            stop_audio(&mut audio);
                            if let Some(handle) = network.take() { shutdown_network(handle).await; }
                            network = identity.clone().and_then(|identity| match spawn_network(identity, &profile) {
                                Ok(handle) => Some(handle),
                                Err(error) => {
                                    send_ui(&events, &repaint, RuntimeEvent::Error(format!("bind UDP port {bind_port}: {error:#}")));
                                    None
                                }
                            });
                        }
                        if let Some(handle) = network.as_ref() { configure_endpoint(handle, &profile).await; }
                    }
                }
            }
            event = network_event(&mut network) => {
                let Some(event) = event else { network = None; continue; };
                let mut forward = true;
                match &event {
                    NetworkEvent::FriendUpdated(friend) => {
                        if let Some(saved) = profile.contacts.iter_mut().find(|item| item.id == friend.id) { *saved = friend.clone(); }
                        else { profile.contacts.push(friend.clone()); }
                        persist(&storage, &mut profile, &events, &repaint, "save friend");
                    }
                    NetworkEvent::FriendApproved(friend) => {
                        upsert_approved(&mut profile.approved_friends, friend.clone());
                        persist(&storage, &mut profile, &events, &repaint, "save approved friend");
                    }
                    NetworkEvent::HostedCommunityUpdated(community) => {
                        profile.hosted_community = Some(community.clone());
                        persist(&storage, &mut profile, &events, &repaint, "save hosted community");
                    }
                    NetworkEvent::MessageReceived(message) => {
                        if !profile.history.iter().any(|saved| saved.id == message.id) {
                            profile.history.push(message.clone());
                            persist(&storage, &mut profile, &events, &repaint, "save message");
                        }
                    }
                    NetworkEvent::MessageAcknowledged { message_id } => {
                        if let Some(message) = pending_outgoing.remove(message_id) {
                            profile.history.push(message);
                            persist(&storage, &mut profile, &events, &repaint, "save sent message");
                        }
                    }
                    NetworkEvent::MessageFailed { message_id, .. } => { pending_outgoing.remove(message_id); }
                    NetworkEvent::VoiceStateChanged { conversation, .. } => match conversation {
                        Some(conversation) if pending_voice_join.as_ref() == Some(conversation) => {
                            pending_voice_join = None;
                            if active_voice.as_ref() != Some(conversation) {
                                stop_audio(&mut audio);
                                if let Some(handle) = network.as_mut() {
                                    drain_voice(handle);
                                    let _ = handle.commands.send(NetworkCommand::SetMuted(true)).await;
                                    let _ = handle.commands.send(NetworkCommand::SetDeafened(false)).await;
                                }
                                match AudioEngine::start() {
                                    Ok(mut engine) => {
                                        engine.set_muted(true);
                                        engine.set_deafened(false);
                                        engine.set_open_mic(profile.open_mic);
                                        engine.set_output_volume(profile.output_volume);
                                        engine.set_input_threshold(profile.input_threshold);
                                        send_ui(&events, &repaint, RuntimeEvent::AudioReady(engine.status()));
                                        if let Some(handle) = network.as_ref() { install_capture_bridge(&mut engine, handle.commands.clone(), conversation.clone()); }
                                        audio = Some(engine);
                                    }
                                    Err(error) => send_ui(&events, &repaint, RuntimeEvent::AudioUnavailable(format!("Voice connected, but local audio is unavailable: {error:#}"))),
                                }
                                active_voice = Some(conversation.clone());
                            }
                        }
                        Some(conversation) if active_voice.as_ref() == Some(conversation) => {}
                        Some(_) => forward = false,
                        None => {
                            // A stale leave/state update for another room must not cancel a
                            // newer requested join. The matching join will start audio above.
                            if pending_voice_join.is_none() {
                                active_voice = None;
                                stop_audio(&mut audio);
                                if let Some(handle) = network.as_mut() { drain_voice(handle); }
                            } else {
                                forward = false;
                            }
                        }
                    },
                    NetworkEvent::Disconnected { peer: None, .. } => {
                        pending_voice_join = None;
                        active_voice = None;
                        stop_audio(&mut audio);
                        if let Some(handle) = network.as_mut() { drain_voice(handle); }
                    }
                    NetworkEvent::Offline { .. } => {
                        pending_voice_join = None;
                        active_voice = None;
                        stop_audio(&mut audio);
                        if let Some(mut handle) = network.take() {
                            drain_voice(&mut handle);
                            shutdown_network(handle).await;
                        }
                    }
                    _ => {}
                }
                if forward { send_ui(&events, &repaint, RuntimeEvent::Network(event)); }
            }
            _ = voice_ticks.tick(), if active_voice.is_some() => {
                if let (Some(engine), Some(handle)) = (audio.as_ref(), network.as_mut()) {
                    let playback = engine.playback_sender();
                    while let Ok(frame) = handle.voice_events.try_recv() { let _ = playback.try_send(frame); }
                }
            }
        }
    }
    stop_audio(&mut audio);
    if let Some(handle) = network.take() {
        shutdown_network(handle).await;
    }
}

async fn network_event(network: &mut Option<NetworkHandle>) -> Option<NetworkEvent> {
    match network {
        Some(handle) => handle.events.recv().await,
        None => std::future::pending().await,
    }
}

fn install_capture_bridge(
    engine: &mut AudioEngine,
    commands: mpsc::Sender<NetworkCommand>,
    conversation: ConversationId,
) {
    let Some(capture) = engine.take_capture_rx() else {
        return;
    };
    let _ = thread::Builder::new()
        .name("thiscord-voice-send".into())
        .spawn(move || {
            while let Ok(frame) = capture.recv() {
                match commands.try_send(NetworkCommand::SendVoice {
                    conversation: conversation.clone(),
                    stream_id: frame.stream_id,
                    sequence: frame.sequence,
                    opus: frame.opus,
                }) {
                    Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => {}
                    Err(mpsc::error::TrySendError::Closed(_)) => break,
                }
            }
        });
}

fn stop_audio(audio: &mut Option<AudioEngine>) {
    if let Some(mut engine) = audio.take() {
        engine.flush();
        engine.stop();
    }
}

fn drain_voice(handle: &mut NetworkHandle) {
    while handle.voice_events.try_recv().is_ok() {}
}

async fn shutdown_network(mut handle: NetworkHandle) {
    let _ = tokio::time::timeout(
        Duration::from_secs(1),
        handle.commands.send(NetworkCommand::Shutdown),
    )
    .await;
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        while handle.events.recv().await.is_some() {}
    })
    .await;
    drain_voice(&mut handle);
}

async fn configure_endpoint(handle: &NetworkHandle, profile: &LocalProfile) {
    if profile.last_advertise.trim().is_empty() {
        return;
    }
    let _ = handle
        .commands
        .send(NetworkCommand::ConfigureEndpoint {
            advertise: profile.last_advertise.trim().to_owned(),
            nickname: profile.nickname.clone(),
        })
        .await;
}

pub fn listener_address(port: u16) -> SocketAddr {
    // Network::spawn binds the wildcard for both IPv4 and IPv6.
    SocketAddr::from((Ipv6Addr::UNSPECIFIED, port))
}

fn spawn_network(identity: Identity, profile: &LocalProfile) -> Result<NetworkHandle> {
    let config = NetworkConfig {
        bind: listener_address(profile.bind_port),
        hosted_community: profile.hosted_community.clone(),
        approved_friends: profile
            .approved_friends
            .iter()
            .map(|friend| friend.peer.clone())
            .collect(),
        ..NetworkConfig::default()
    };
    Network::spawn(identity, config)
}

fn settings_from(profile: &LocalProfile) -> UserSettings {
    UserSettings {
        nickname: profile.nickname.clone(),
        output_volume: profile.output_volume,
        input_threshold: profile.input_threshold,
        open_mic: profile.open_mic,
    }
}

fn upsert_approved(friends: &mut Vec<ApprovedFriend>, friend: ApprovedFriend) {
    if let Some(existing) = friends.iter_mut().find(|item| item.peer == friend.peer) {
        *existing = friend;
    } else {
        friends.push(friend);
    }
}

fn persist(
    storage: &Storage,
    profile: &mut LocalProfile,
    events: &std_mpsc::SyncSender<RuntimeEvent>,
    repaint: &WakeUi,
    context: &str,
) {
    trim_profile_history(&mut profile.history);
    if let Err(error) = storage.save_profile(profile.clone()) {
        send_ui(
            events,
            repaint,
            RuntimeEvent::Error(format!("{context}: {error:#}")),
        );
    }
}

fn trim_profile_history(history: &mut Vec<ChatMessage>) {
    if history.len() > MAX_HISTORY_TOTAL {
        history.drain(..history.len() - MAX_HISTORY_TOTAL);
    }
    let mut seen = HashMap::<ConversationId, usize>::new();
    history.reverse();
    history.retain(|message| {
        let count = seen.entry(message.conversation.clone()).or_default();
        *count += 1;
        *count <= MAX_HISTORY_PER_CONVERSATION
    });
    history.reverse();
}

fn send_ui(events: &std_mpsc::SyncSender<RuntimeEvent>, repaint: &WakeUi, event: RuntimeEvent) {
    // Never block runtime shutdown behind a suspended renderer. Network and
    // storage paths already apply their own bounds; this queue is deliberately
    // large enough for a full repaint burst.
    if events.try_send(event).is_ok() {
        repaint();
    }
}

fn validate_advertise(advertise: &str) -> std::result::Result<(), String> {
    let advertise = advertise.trim();
    if advertise.is_empty() {
        return Ok(());
    }
    parse_reachable_endpoint(advertise).map(|_| ()).map_err(|_| {
        "Enter a numeric IPv4 address or bracketed IPv6 address with its UDP port, such as 203.0.113.10:7462"
            .into()
    })
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_state_restores_contacts_community_and_history() {
        let conversation = ConversationId::Direct(PeerId("friend".into()));
        let mut profile = LocalProfile {
            nickname: "QA Owner".into(),
            ..LocalProfile::default()
        };
        profile.contacts.push(crate::model::PeerSummary {
            id: PeerId("friend".into()),
            name: "QA Friend".into(),
            online: false,
        });
        profile.hosted_community = Some(crate::model::CommunityDefinition {
            id: crate::model::CommunityId::new(),
            name: "QA Community".into(),
            channels: Vec::new(),
            banned_peers: Vec::new(),
        });
        profile.history.push(ChatMessage {
            id: MessageId("1".into()),
            conversation: conversation.clone(),
            sender: PeerId("friend".into()),
            sender_name: "QA Friend".into(),
            text: "hello".into(),
            timestamp_ms: 1,
        });
        let initial = initial_state(&profile, Some(PeerId("self".into())));
        assert_eq!(initial.nickname.as_deref(), Some("QA Owner"));
        assert_eq!(initial.contacts.len(), 1);
        assert_eq!(initial.communities.len(), 1);
        assert_eq!(initial.messages[&conversation].len(), 1);
    }

    #[test]
    fn endpoint_validation_accepts_numeric_socket_addresses_only() {
        assert!(validate_advertise("203.0.113.10:7462").is_ok());
        assert!(validate_advertise("[2001:db8::1]:7462").is_ok());
        assert!(validate_advertise("").is_ok());
        assert!(validate_advertise("https://voice.example.com:7462").is_err());
        assert!(validate_advertise("voice.example.com:7462").is_err());
        assert!(validate_advertise("0.0.0.0:7462").is_err());
    }

    #[test]
    fn in_memory_history_uses_the_same_bounds_as_storage() {
        let conversation = ConversationId::Direct(PeerId("friend".into()));
        let mut history = (0..500)
            .map(|index| ChatMessage {
                id: MessageId(index.to_string()),
                conversation: conversation.clone(),
                sender: PeerId("friend".into()),
                sender_name: "Friend".into(),
                text: "hello".into(),
                timestamp_ms: index,
            })
            .collect();
        trim_profile_history(&mut history);
        assert_eq!(history.len(), MAX_HISTORY_PER_CONVERSATION);
        assert_eq!(history[0].id.0, "300");
    }

    #[cfg(windows)]
    #[test]
    fn runtime_drop_completes_promptly_without_a_profile() {
        let dir = tempfile::tempdir().expect("temporary runtime directory");
        let started = std::time::Instant::now();
        let runtime =
            AppRuntime::start_terminal(dir.path().to_owned(), None).expect("start empty runtime");
        drop(runtime);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "runtime shutdown exceeded five seconds"
        );
    }
}
