use crate::{
    Identity,
    model::{parse_reachable_endpoint, *},
};
use anyhow::{Context, Result, anyhow, bail};
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn::{Connection, Endpoint, RecvStream, SendStream};
use rand::RngCore;
use rustls::{
    DigitallySignedStruct, DistinguishedName, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime},
    server::danger::{ClientCertVerified, ClientCertVerifier},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{Arc, mpsc as std_mpsc},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{
    sync::{Semaphore, mpsc, oneshot},
    time::timeout,
};

const ALPN: &[u8] = b"thiscord/2";
const MAX_CONTROL: usize = 16 * 1024;
const MAX_DATAGRAM: usize = 1_000;
const MAX_NAME: usize = 64;
const MAX_TEXT: usize = 4_000;
const MAX_CHANNELS: usize = 32;
const MAX_PEOPLE: usize = 8;
const MAX_ACTIVE_LINKS: usize = 64;
const INVITE_LIFETIME: Duration = Duration::from_secs(15 * 60);
const ADMISSION_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Debug)]
pub struct NetworkConfig {
    pub bind: SocketAddr,
    pub advertise: Option<String>,
    pub nickname: String,
    pub hosted_community: Option<CommunityDefinition>,
    pub approved_friends: Vec<PeerId>,
    pub command_capacity: usize,
    pub event_capacity: usize,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 7462),
            advertise: None,
            nickname: String::new(),
            hosted_community: None,
            approved_friends: Vec::new(),
            command_capacity: 128,
            event_capacity: 256,
        }
    }
}

pub struct NetworkHandle {
    pub local_addr: SocketAddr,
    pub commands: mpsc::Sender<NetworkCommand>,
    pub events: mpsc::Receiver<NetworkEvent>,
    pub voice_events: std_mpsc::Receiver<ReceivedVoice>,
}

pub struct Network;

impl Network {
    pub fn spawn(identity: Identity, config: NetworkConfig) -> Result<NetworkHandle> {
        let server_config = server_config(&identity)?;
        let endpoint = if let SocketAddr::V6(address) = config.bind
            && address.ip().is_unspecified()
        {
            // Windows defaults server sockets to IPv6-only, even on the wildcard.
            let socket = socket2::Socket::new(
                socket2::Domain::IPV6,
                socket2::Type::DGRAM,
                Some(socket2::Protocol::UDP),
            )
            .context("create QUIC UDP socket")?;
            socket.set_only_v6(false).context("enable IPv4 and IPv6")?;
            socket
                .bind(&config.bind.into())
                .context("bind QUIC UDP socket")?;
            Endpoint::new(
                quinn::EndpointConfig::default(),
                Some(server_config),
                socket.into(),
                Arc::new(quinn::TokioRuntime),
            )
        } else {
            Endpoint::server(server_config, config.bind)
        }
        .context("bind QUIC UDP endpoint")?;
        let local_addr = endpoint.local_addr().context("read QUIC UDP endpoint")?;
        let (commands_tx, commands_rx) = mpsc::channel(config.command_capacity.max(1));
        let (events_tx, events_rx) = mpsc::channel(config.event_capacity.max(1));
        let (internal_tx, internal_rx) = mpsc::channel(256);
        let (voice_tx, voice_rx) = std_mpsc::sync_channel(64);
        tokio::spawn(accept_loop(
            endpoint.clone(),
            internal_tx.clone(),
            Arc::new(Semaphore::new(MAX_ACTIVE_LINKS)),
        ));
        tokio::spawn(run_manager(
            identity,
            config,
            endpoint,
            commands_rx,
            events_tx,
            voice_tx,
            internal_tx,
            internal_rx,
        ));
        Ok(NetworkHandle {
            local_addr,
            commands: commands_tx,
            events: events_rx,
            voice_events: voice_rx,
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
enum WirePurpose {
    Friend,
    Community(CommunityId),
}

impl From<&InvitePurpose> for WirePurpose {
    fn from(value: &InvitePurpose) -> Self {
        match value {
            InvitePurpose::Friend => Self::Friend,
            InvitePurpose::Community { community_id } => Self::Community(community_id.clone()),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct AdmissionHello {
    token: String,
    purpose: WirePurpose,
    nickname: String,
}

#[derive(Debug, Serialize, Deserialize)]
enum AdmissionResponse {
    Accepted {
        peer: PeerSummary,
        community: Option<CommunitySnapshot>,
    },
    Rejected(String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
enum WireControl {
    Chat(ChatMessage),
    Ack {
        message_id: MessageId,
        conversation: ConversationId,
    },
    Community(CommunitySnapshot),
    Nickname(String),
    VoiceJoin {
        conversation: ConversationId,
        muted: bool,
        deafened: bool,
    },
    VoiceLeave,
    VoiceState {
        conversation: Option<ConversationId>,
        participants: Vec<VoiceParticipant>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct WireVoice {
    conversation: ConversationId,
    sender: Option<PeerId>,
    stream_id: u64,
    sequence: u32,
    opus: Vec<u8>,
}

#[derive(Clone)]
struct Link {
    connection: Connection,
    stable_id: usize,
    name: String,
    writer: mpsc::Sender<OutboundControl>,
}

struct OutboundControl {
    control: WireControl,
    message_id: Option<MessageId>,
}

struct Capability {
    purpose: WirePurpose,
    expires: Instant,
}

struct PendingAck {
    peer: PeerId,
    conversation: ConversationId,
    stable_id: usize,
}

enum Internal {
    Admission {
        connection: Connection,
        peer: PeerId,
        hello: AdmissionHello,
        reply:
            oneshot::Sender<std::result::Result<(PeerSummary, Option<CommunitySnapshot>), String>>,
    },
    Connected {
        connection: Connection,
        peer: PeerId,
        name: String,
        purpose: WirePurpose,
        community: Option<CommunitySnapshot>,
        approved: Option<ApprovedFriend>,
        attempt: u64,
    },
    ConnectFailed {
        attempt: Option<u64>,
        reason: String,
    },
    Control {
        peer: PeerId,
        purpose: WirePurpose,
        stable_id: usize,
        control: WireControl,
    },
    Datagram {
        peer: PeerId,
        purpose: WirePurpose,
        stable_id: usize,
        voice: WireVoice,
    },
    Closed {
        peer: PeerId,
        purpose: WirePurpose,
        stable_id: usize,
        reason: String,
    },
    SendFailed {
        peer: PeerId,
        purpose: WirePurpose,
        stable_id: usize,
        message_id: Option<MessageId>,
        reason: String,
    },
    AckTimeout {
        message_id: MessageId,
        stable_id: usize,
    },
}

struct Manager {
    identity: Identity,
    endpoint: Endpoint,
    events: mpsc::Sender<NetworkEvent>,
    voice: std_mpsc::SyncSender<ReceivedVoice>,
    internal: mpsc::Sender<Internal>,
    advertised: Option<String>,
    nickname: String,
    hosted_community: Option<CommunitySnapshot>,
    joined_community: Option<CommunitySnapshot>,
    friend_links: HashMap<PeerId, Link>,
    community_links: HashMap<PeerId, Link>,
    community_host: Option<(PeerId, Link)>,
    capabilities: HashMap<[u8; 32], Capability>,
    friend_invite: Option<String>,
    community_invite: Option<String>,
    kicked: HashSet<PeerId>,
    approved_friends: HashSet<PeerId>,
    pending: HashMap<MessageId, PendingAck>,
    current_voice: Option<ConversationId>,
    voice_states: HashMap<PeerId, VoiceParticipant>,
    guest_voice_states: Vec<VoiceParticipant>,
    voice_rooms: HashMap<PeerId, ConversationId>,
    remote_direct_voice: HashMap<PeerId, ConversationId>,
    muted: bool,
    deafened: bool,
    connect_attempt: u64,
    online: bool,
}

#[allow(clippy::too_many_arguments)]
async fn run_manager(
    identity: Identity,
    config: NetworkConfig,
    endpoint: Endpoint,
    mut commands: mpsc::Receiver<NetworkCommand>,
    events: mpsc::Sender<NetworkEvent>,
    voice: std_mpsc::SyncSender<ReceivedVoice>,
    internal_tx: mpsc::Sender<Internal>,
    mut internal_rx: mpsc::Receiver<Internal>,
) {
    let configured_advertise = config.advertise;
    let rejected_advertise = configured_advertise
        .as_deref()
        .is_some_and(|endpoint| parse_reachable_endpoint(endpoint).is_err());
    let advertised =
        configured_advertise.filter(|endpoint| parse_reachable_endpoint(endpoint).is_ok());
    let kicked = config
        .hosted_community
        .as_ref()
        .map(|c| c.banned_peers.iter().cloned().collect())
        .unwrap_or_default();
    let community = config.hosted_community.map(|c| CommunitySnapshot {
        id: c.id,
        name: c.name,
        owner: identity.peer_id().clone(),
        channels: c.channels,
        members: Vec::new(),
    });
    let mut manager = Manager {
        identity,
        endpoint,
        events,
        voice,
        internal: internal_tx,
        advertised,
        nickname: config.nickname,
        hosted_community: community,
        joined_community: None,
        friend_links: HashMap::new(),
        community_links: HashMap::new(),
        community_host: None,
        capabilities: HashMap::new(),
        friend_invite: None,
        community_invite: None,
        kicked,
        approved_friends: config.approved_friends.into_iter().collect(),
        pending: HashMap::new(),
        current_voice: None,
        voice_states: HashMap::new(),
        guest_voice_states: Vec::new(),
        voice_rooms: HashMap::new(),
        remote_direct_voice: HashMap::new(),
        muted: false,
        deafened: false,
        connect_attempt: 0,
        online: true,
    };
    if rejected_advertise {
        manager.fail("advertised endpoint must be a reachable IP socket address");
    } else if manager.advertised.is_some() && valid_name(&manager.nickname) {
        manager.refresh_invites();
    }
    manager.emit_hosted_state();
    loop {
        tokio::select! {
            Some(command) = commands.recv() => {
                if matches!(command, NetworkCommand::Shutdown) { manager.disconnect("shutdown").await; break; }
                manager.command(command).await;
            }
            Some(event) = internal_rx.recv() => manager.internal(event).await,
            else => { manager.disconnect("command channel closed").await; break; }
        }
    }
}

impl Manager {
    fn emit(&self, event: NetworkEvent) {
        let _ = self.events.try_send(event);
    }
    fn fail(&self, message: impl Into<String>) {
        self.emit(NetworkEvent::Error(message.into()));
    }

    async fn command(&mut self, command: NetworkCommand) {
        match command {
            NetworkCommand::ConfigureEndpoint {
                advertise,
                nickname,
            } => self.configure_endpoint(advertise, nickname),
            NetworkCommand::Host {
                bind,
                advertise,
                name,
            } => self.host(bind, advertise, name),
            NetworkCommand::Join { invite, nickname } => self.connect(invite, nickname, true),
            NetworkCommand::ConnectFriend { invite, nickname } => {
                self.connect(invite, nickname, false)
            }
            NetworkCommand::ReconnectFriend { friend, nickname } => {
                self.reconnect_friend(friend, nickname)
            }
            NetworkCommand::SendMessage {
                message_id,
                conversation,
                text,
            } => self.send_message(message_id, conversation, text),
            NetworkCommand::JoinVoice { conversation } => self.join_voice(conversation),
            NetworkCommand::LeaveVoice => self.leave_voice(),
            NetworkCommand::SetMuted(value) => {
                self.muted = value;
                self.refresh_voice_state();
            }
            NetworkCommand::SetDeafened(value) => {
                self.deafened = value;
                self.refresh_voice_state();
            }
            NetworkCommand::SendVoice {
                conversation,
                stream_id,
                sequence,
                opus,
            } => self.send_voice(conversation, stream_id, sequence, opus),
            NetworkCommand::CreateChannel { name, kind } => self.create_channel(name, kind),
            NetworkCommand::Kick { peer } => self.kick(peer),
            NetworkCommand::SetNickname(name) => self.set_nickname(name),
            NetworkCommand::RefreshInvites => self.refresh_invites(),
            NetworkCommand::RevokeInvites => {
                self.capabilities.clear();
                self.friend_invite = None;
                self.community_invite = None;
                self.emit_listening();
            }
            NetworkCommand::Disconnect => self.disconnect("disconnected").await,
            NetworkCommand::Shutdown => unreachable!(),
        }
    }

    fn configure_endpoint(&mut self, advertise: String, nickname: String) {
        if !self.online {
            return self
                .fail("network is offline; save connection settings to start a new listener");
        }
        if parse_reachable_endpoint(&advertise).is_err() {
            return self.fail("advertised endpoint must be a reachable IP socket address");
        }
        if !valid_name(&nickname) {
            return self.fail("nickname must be 1-64 UTF-8 bytes");
        }
        self.advertised = Some(advertise);
        self.nickname = nickname;
        self.refresh_invites();
        self.emit_community();
    }

    fn host(&mut self, bind: SocketAddr, advertise: String, name: String) {
        if !self.online {
            return self
                .fail("network is offline; save connection settings to start a new listener");
        }
        if !valid_name(&name) {
            return self.fail("community name must be 1-64 UTF-8 bytes");
        }
        let actual = match self.endpoint.local_addr() {
            Ok(a) => a,
            Err(e) => return self.fail(format!("read bound endpoint: {e}")),
        };
        if bind.port() != 0 && actual != bind {
            return self.fail(format!(
                "network is bound to {actual}, not requested {bind}"
            ));
        }
        if parse_reachable_endpoint(&advertise).is_err() {
            return self.fail("advertised endpoint must be a reachable IP socket address");
        }
        self.advertised = Some(advertise);
        if self.nickname.is_empty() {
            return self.fail("configure a nickname before hosting a community");
        }
        if self.hosted_community.is_none() {
            self.hosted_community = Some(CommunitySnapshot {
                id: CommunityId::new(),
                name,
                owner: self.identity.peer_id().clone(),
                channels: vec![
                    ChannelSummary {
                        id: ChannelId::new(),
                        name: "general".into(),
                        kind: ChannelKind::Text,
                    },
                    ChannelSummary {
                        id: ChannelId::new(),
                        name: "General".into(),
                        kind: ChannelKind::Voice,
                    },
                ],
                members: Vec::new(),
            });
        }
        self.refresh_invites();
        self.emit_hosted_state();
        self.emit_community();
    }

    fn refresh_invites(&mut self) {
        if !self.online {
            return self
                .fail("network is offline; save connection settings to start a new listener");
        }
        self.capabilities.clear();
        let Some(endpoint) = self.advertised.clone() else {
            return self.fail("host before generating invites");
        };
        self.friend_invite = self
            .make_invite(endpoint.clone(), InvitePurpose::Friend)
            .ok();
        self.community_invite = self
            .hosted_community
            .as_ref()
            .map(|c| InvitePurpose::Community {
                community_id: c.id.clone(),
            })
            .and_then(|p| self.make_invite(endpoint, p).ok());
        self.emit_listening();
    }

    fn make_invite(&mut self, endpoint: String, purpose: InvitePurpose) -> Result<String> {
        let mut token = [0u8; 32];
        rand::rng().fill_bytes(&mut token);
        let token_text = {
            use base64::Engine as _;
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(token)
        };
        self.capabilities.insert(
            Sha256::digest(token).into(),
            Capability {
                purpose: (&purpose).into(),
                expires: Instant::now() + INVITE_LIFETIME,
            },
        );
        Invite {
            version: 2,
            endpoint,
            certificate_sha256: self.identity.certificate_sha256().to_owned(),
            token: token_text,
            purpose,
        }
        .encode()
        .map_err(Into::into)
    }

    fn emit_listening(&self) {
        if let Some(endpoint) = &self.advertised {
            self.emit(NetworkEvent::Listening {
                endpoint: endpoint.clone(),
                // An empty value deliberately clears a previously displayed invite
                // after revocation; it never represents an invitation on the wire.
                friend_invite: self.friend_invite.clone().unwrap_or_default(),
                community_invite: self.community_invite.clone(),
            });
        }
    }

    fn connect(&mut self, encoded: String, nickname: String, community_expected: bool) {
        if !self.online {
            return self
                .fail("network is offline; save connection settings to start a new listener");
        }
        if !valid_name(&nickname) {
            return self.fail("nickname must be 1-64 UTF-8 bytes");
        }
        let invite = match Invite::decode(&encoded) {
            Ok(i) => i,
            Err(e) => return self.fail(e),
        };
        if community_expected != matches!(invite.purpose, InvitePurpose::Community { .. }) {
            return self.fail("invite purpose does not match command");
        }
        let address = match parse_reachable_endpoint(&invite.endpoint) {
            Ok(a) => a,
            Err(_) => return self.fail("invite endpoint is invalid"),
        };
        let pin: [u8; 32] = match hex::decode(&invite.certificate_sha256)
            .ok()
            .and_then(|v| v.try_into().ok())
        {
            Some(p) => p,
            None => return self.fail("invite certificate pin is invalid"),
        };
        self.emit(NetworkEvent::Connecting);
        let endpoint = self.endpoint.clone();
        let identity = self.identity.clone();
        let internal = self.internal.clone();
        self.connect_attempt = self.connect_attempt.wrapping_add(1);
        let attempt = self.connect_attempt;
        tokio::spawn(async move {
            let result = connect_outbound(
                endpoint,
                identity,
                address,
                pin,
                invite,
                nickname,
                internal.clone(),
                attempt,
            )
            .await;
            if let Err(e) = result {
                let _ = internal
                    .send(Internal::ConnectFailed {
                        attempt: Some(attempt),
                        reason: e.to_string(),
                    })
                    .await;
            }
        });
    }

    fn reconnect_friend(&mut self, friend: ApprovedFriend, nickname: String) {
        if !valid_name(&nickname) {
            return self.fail("nickname must be 1-64 UTF-8 bytes");
        }
        let invite = Invite {
            version: 2,
            endpoint: friend.endpoint,
            certificate_sha256: friend.certificate_sha256,
            token: String::new(),
            purpose: InvitePurpose::Friend,
        };
        let encoded = match invite.encode() {
            Ok(value) => value,
            Err(e) => return self.fail(e.to_string()),
        };
        self.connect(encoded, nickname, false);
    }

    fn send_message(&mut self, message_id: MessageId, conversation: ConversationId, text: String) {
        if text.is_empty() || text.len() > MAX_TEXT {
            return self.emit(NetworkEvent::MessageFailed {
                message_id,
                reason: "message must be 1-4000 UTF-8 bytes".into(),
            });
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let chat = ChatMessage {
            id: message_id.clone(),
            conversation: conversation.clone(),
            sender: self.identity.peer_id().clone(),
            sender_name: self.nickname.clone(),
            text,
            timestamp_ms: now,
        };
        match &conversation {
            ConversationId::Direct(peer) => {
                let Some(link) = self.friend_links.get(peer) else {
                    return self.emit(NetworkEvent::MessageFailed {
                        message_id,
                        reason: "friend is offline; message was not submitted".into(),
                    });
                };
                self.send_pending(
                    link.clone(),
                    peer.clone(),
                    conversation,
                    message_id,
                    WireControl::Chat(chat),
                );
            }
            ConversationId::Channel { community, channel } => {
                if let Some(local) = &self.hosted_community {
                    if &local.id != community
                        || !local
                            .channels
                            .iter()
                            .any(|c| &c.id == channel && c.kind == ChannelKind::Text)
                    {
                        return self.emit(NetworkEvent::MessageFailed {
                            message_id,
                            reason: "unknown text channel".into(),
                        });
                    }
                    self.emit(NetworkEvent::MessageReceived(chat.clone()));
                    self.broadcast_community(WireControl::Chat(chat), None);
                    self.emit(NetworkEvent::MessageAcknowledged { message_id });
                } else if let Some((host, link)) = &self.community_host {
                    let valid = self.joined_community.as_ref().is_some_and(|c| {
                        &c.id == community
                            && c.channels
                                .iter()
                                .any(|x| &x.id == channel && x.kind == ChannelKind::Text)
                    });
                    if !valid {
                        return self.emit(NetworkEvent::MessageFailed {
                            message_id,
                            reason: "unknown text channel".into(),
                        });
                    }
                    self.send_pending(
                        link.clone(),
                        host.clone(),
                        conversation,
                        message_id,
                        WireControl::Chat(chat),
                    );
                } else {
                    self.emit(NetworkEvent::MessageFailed {
                        message_id,
                        reason: "community host is offline; message was not submitted".into(),
                    });
                }
            }
        }
    }

    fn send_pending(
        &mut self,
        link: Link,
        peer: PeerId,
        conversation: ConversationId,
        id: MessageId,
        control: WireControl,
    ) {
        self.pending.insert(
            id.clone(),
            PendingAck {
                peer,
                conversation,
                stable_id: link.stable_id,
            },
        );
        if let Err(reason) = queue_control(&link, control, Some(id.clone())) {
            self.pending.remove(&id);
            self.emit(NetworkEvent::MessageFailed {
                message_id: id,
                reason,
            });
            return;
        }
        let tx = self.internal.clone();
        let stable_id = link.stable_id;
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(10)).await;
            let _ = tx
                .send(Internal::AckTimeout {
                    message_id: id,
                    stable_id,
                })
                .await;
        });
    }

    fn create_channel(&mut self, name: String, kind: ChannelKind) {
        if !valid_name(&name) {
            return self.fail("channel name must be 1-64 UTF-8 bytes");
        }
        let Some(community) = self.hosted_community.as_mut() else {
            return self.fail("only a community host can create channels");
        };
        if community.channels.len() >= MAX_CHANNELS {
            return self.fail("community already has 32 channels");
        }
        community.channels.push(ChannelSummary {
            id: ChannelId::new(),
            name,
            kind,
        });
        self.emit_hosted_state();
        self.emit_community();
    }

    fn kick(&mut self, peer: PeerId) {
        let Some(link) = self.community_links.remove(&peer) else {
            return self.fail("peer is not a community member");
        };
        self.kicked.insert(peer.clone());
        link.connection.close(2u32.into(), b"kicked");
        self.voice_states.remove(&peer);
        self.voice_rooms.remove(&peer);
        self.emit(NetworkEvent::Disconnected {
            peer: Some(peer),
            reason: "kicked".into(),
        });
        self.emit_hosted_state();
        self.emit_community();
        self.broadcast_voice_state();
    }

    fn set_nickname(&mut self, name: String) {
        if !valid_name(&name) {
            return self.fail("nickname must be 1-64 UTF-8 bytes");
        }
        self.nickname = name.clone();
        for link in self
            .friend_links
            .values()
            .chain(self.community_links.values())
            .chain(self.community_host.iter().map(|(_, l)| l))
        {
            let _ = queue_control(link, WireControl::Nickname(name.clone()), None);
        }
    }

    fn join_voice(&mut self, conversation: ConversationId) {
        if !self.voice_conversation_exists(&conversation) {
            return self.fail("voice conversation is unavailable or is not a voice channel");
        }
        if self.current_voice.as_ref() == Some(&conversation) {
            return;
        }
        self.leave_voice();
        self.current_voice = Some(conversation.clone());
        self.voice_states.insert(
            self.identity.peer_id().clone(),
            VoiceParticipant {
                peer: self.identity.peer_id().clone(),
                muted: self.muted,
                deafened: self.deafened,
            },
        );
        match &conversation {
            ConversationId::Direct(peer) => {
                if let Some(link) = self.friend_links.get(peer) {
                    let _ = queue_control(
                        link,
                        WireControl::VoiceJoin {
                            conversation,
                            muted: self.muted,
                            deafened: self.deafened,
                        },
                        None,
                    );
                }
            }
            ConversationId::Channel { .. } => {
                if let Some((_, link)) = &self.community_host {
                    let _ = queue_control(
                        link,
                        WireControl::VoiceJoin {
                            conversation,
                            muted: self.muted,
                            deafened: self.deafened,
                        },
                        None,
                    );
                } else {
                    self.broadcast_voice_state();
                }
            }
        }
        self.emit_voice_state();
    }

    fn leave_voice(&mut self) {
        let Some(old) = self.current_voice.take() else {
            return;
        };
        self.guest_voice_states.clear();
        self.voice_states.remove(self.identity.peer_id());
        match old {
            ConversationId::Direct(peer) => {
                if let Some(link) = self.friend_links.get(&peer) {
                    let _ = queue_control(link, WireControl::VoiceLeave, None);
                }
            }
            ConversationId::Channel { .. } => {
                if let Some((_, link)) = &self.community_host {
                    let _ = queue_control(link, WireControl::VoiceLeave, None);
                } else {
                    self.broadcast_voice_state();
                }
            }
        }
        self.emit_voice_state();
    }

    fn refresh_voice_state(&mut self) {
        let Some(conversation) = self.current_voice.clone() else {
            return;
        };
        self.voice_states.insert(
            self.identity.peer_id().clone(),
            VoiceParticipant {
                peer: self.identity.peer_id().clone(),
                muted: self.muted,
                deafened: self.deafened,
            },
        );
        match &conversation {
            ConversationId::Direct(peer) => {
                if let Some(link) = self.friend_links.get(peer) {
                    let _ = queue_control(
                        link,
                        WireControl::VoiceJoin {
                            conversation,
                            muted: self.muted,
                            deafened: self.deafened,
                        },
                        None,
                    );
                }
            }
            ConversationId::Channel { .. } => {
                if let Some((_, link)) = &self.community_host {
                    let _ = queue_control(
                        link,
                        WireControl::VoiceJoin {
                            conversation,
                            muted: self.muted,
                            deafened: self.deafened,
                        },
                        None,
                    );
                } else {
                    self.broadcast_voice_state();
                }
            }
        }
        self.emit_voice_state();
    }

    fn send_voice(
        &self,
        conversation: ConversationId,
        stream_id: u64,
        sequence: u32,
        opus: Vec<u8>,
    ) {
        if self.current_voice.as_ref() != Some(&conversation)
            || self.muted
            || opus.is_empty()
            || opus.len() > MAX_DATAGRAM
        {
            return;
        }
        let voice = WireVoice {
            conversation: conversation.clone(),
            sender: None,
            stream_id,
            sequence,
            opus,
        };
        match conversation {
            ConversationId::Direct(peer) => {
                if let Some(link) = self.friend_links.get(&peer) {
                    send_datagram(&link.connection, &voice);
                }
            }
            ConversationId::Channel { .. } => {
                if let Some((_, link)) = &self.community_host {
                    send_datagram(&link.connection, &voice);
                } else {
                    let mut forwarded = voice;
                    forwarded.sender = Some(self.identity.peer_id().clone());
                    self.broadcast_voice_datagram(&forwarded, None);
                }
            }
        }
    }

    fn voice_conversation_exists(&self, conversation: &ConversationId) -> bool {
        match conversation {
            ConversationId::Direct(peer) => self.friend_links.contains_key(peer),
            ConversationId::Channel { community, channel } => self
                .hosted_community
                .as_ref()
                .or(self.joined_community.as_ref())
                .is_some_and(|c| {
                    &c.id == community
                        && c.channels
                            .iter()
                            .any(|x| &x.id == channel && x.kind == ChannelKind::Voice)
                }),
        }
    }

    async fn internal(&mut self, event: Internal) {
        match event {
            Internal::Admission {
                connection,
                peer,
                hello,
                reply,
            } => self.admit(connection, peer, hello, reply),
            Internal::Connected {
                connection,
                peer,
                name,
                purpose,
                community,
                approved,
                attempt,
            } => {
                if attempt == self.connect_attempt {
                    self.connected(connection, peer, name, purpose, community, approved);
                }
            }
            Internal::ConnectFailed { attempt, reason } => {
                if attempt.is_none_or(|attempt| attempt == self.connect_attempt) {
                    self.emit(NetworkEvent::Disconnected { peer: None, reason });
                }
            }
            Internal::Control {
                peer,
                purpose,
                stable_id,
                control,
            } => {
                if self.is_current_link(&peer, &purpose, stable_id) {
                    self.control(peer, purpose, control);
                }
            }
            Internal::Datagram {
                peer,
                purpose,
                stable_id,
                voice,
            } => {
                if self.is_current_link(&peer, &purpose, stable_id) {
                    self.datagram(peer, purpose, voice);
                }
            }
            Internal::Closed {
                peer,
                purpose,
                stable_id,
                reason,
            } => {
                if self.is_current_link(&peer, &purpose, stable_id) {
                    self.closed(peer, purpose, reason);
                }
            }
            Internal::SendFailed {
                peer,
                purpose,
                stable_id,
                message_id,
                reason,
            } => {
                if self.is_current_link(&peer, &purpose, stable_id) {
                    if let Some(message_id) = message_id {
                        if self
                            .pending
                            .get(&message_id)
                            .is_some_and(|pending| pending.stable_id == stable_id)
                        {
                            self.pending.remove(&message_id);
                            self.emit(NetworkEvent::MessageFailed { message_id, reason });
                        }
                    } else {
                        self.fail(reason);
                    }
                }
            }
            Internal::AckTimeout {
                message_id,
                stable_id,
            } => {
                if self
                    .pending
                    .get(&message_id)
                    .is_some_and(|pending| pending.stable_id == stable_id)
                {
                    self.pending.remove(&message_id);
                    self.emit(NetworkEvent::MessageFailed {
                        message_id,
                        reason: "message acknowledgment timed out".into(),
                    });
                }
            }
        }
    }

    fn admit(
        &mut self,
        connection: Connection,
        peer: PeerId,
        hello: AdmissionHello,
        reply: oneshot::Sender<
            std::result::Result<(PeerSummary, Option<CommunitySnapshot>), String>,
        >,
    ) {
        let reject = |reply: oneshot::Sender<_>, reason: &str| {
            let _ = reply.send(Err(reason.into()));
        };
        if !valid_name(&hello.nickname) {
            return reject(reply, "nickname must be 1-64 UTF-8 bytes");
        }
        if matches!(hello.purpose, WirePurpose::Community(_)) && self.kicked.contains(&peer) {
            return reject(reply, "this identity was removed from the community");
        }
        let approved_reconnect = hello.token.is_empty()
            && hello.purpose == WirePurpose::Friend
            && self.approved_friends.contains(&peer);
        if !approved_reconnect {
            let token_bytes = {
                use base64::Engine as _;
                base64::engine::general_purpose::URL_SAFE_NO_PAD
                    .decode(&hello.token)
                    .ok()
            };
            let Some(token_bytes) = token_bytes else {
                return reject(reply, "invalid admission token");
            };
            if token_bytes.len() != 32 {
                return reject(reply, "invalid admission token");
            }
            let key: [u8; 32] = Sha256::digest(&token_bytes).into();
            let Some(cap) = self.capabilities.get(&key) else {
                return reject(reply, "unknown or revoked admission token");
            };
            if !capability_is_live(cap) {
                self.capabilities.remove(&key);
                return reject(reply, "admission token expired");
            }
            if cap.purpose != hello.purpose {
                return reject(reply, "admission token purpose mismatch");
            }
        }
        if self.friend_links.len()
            + self.community_links.len()
            + usize::from(self.community_host.is_some())
            >= MAX_ACTIVE_LINKS
            && !self.is_known_link(&peer, &hello.purpose)
        {
            return reject(reply, "host connection limit reached");
        }
        match &hello.purpose {
            WirePurpose::Community(id) => {
                let Some(community) = self.hosted_community.as_ref() else {
                    return reject(reply, "community is not hosted");
                };
                if &community.id != id {
                    return reject(reply, "wrong community");
                }
                if self.community_links.len() + 1 >= MAX_PEOPLE
                    && !self.community_links.contains_key(&peer)
                {
                    return reject(reply, "community is full (8 people maximum)");
                }
            }
            WirePurpose::Friend => {}
        }
        let summary = PeerSummary {
            id: peer.clone(),
            name: hello.nickname.clone(),
            online: true,
        };
        let community = match &hello.purpose {
            WirePurpose::Community(_) => self.community_snapshot(),
            WirePurpose::Friend => None,
        };
        match &hello.purpose {
            WirePurpose::Friend => {
                self.approved_friends.insert(peer.clone());
                let approved = ApprovedFriend {
                    peer: peer.clone(),
                    name: hello.nickname.clone(),
                    endpoint: connection.remote_address().to_string(),
                    certificate_sha256: peer.0.clone(),
                };
                let link = make_link(
                    connection.clone(),
                    hello.nickname.clone(),
                    peer.clone(),
                    WirePurpose::Friend,
                    self.internal.clone(),
                );
                if let Some(old) = self.friend_links.insert(peer.clone(), link) {
                    old.connection.close(4u32.into(), b"replaced");
                }
                self.emit(NetworkEvent::FriendUpdated(summary.clone()));
                self.emit(NetworkEvent::FriendApproved(approved));
            }
            WirePurpose::Community(_) => {
                let link = make_link(
                    connection.clone(),
                    hello.nickname.clone(),
                    peer.clone(),
                    hello.purpose.clone(),
                    self.internal.clone(),
                );
                if let Some(old) = self.community_links.insert(peer.clone(), link) {
                    old.connection.close(4u32.into(), b"replaced");
                }
                self.emit_community();
            }
        }
        let _ = reply.send(Ok((
            PeerSummary {
                id: self.identity.peer_id().clone(),
                name: self.nickname.clone(),
                online: true,
            },
            community,
        )));
        self.emit(NetworkEvent::Connected { peer: summary });
    }

    fn connected(
        &mut self,
        connection: Connection,
        peer: PeerId,
        name: String,
        purpose: WirePurpose,
        community: Option<CommunitySnapshot>,
        approved: Option<ApprovedFriend>,
    ) {
        let summary = PeerSummary {
            id: peer.clone(),
            name: name.clone(),
            online: true,
        };
        match purpose {
            WirePurpose::Friend => {
                let link = make_link(
                    connection,
                    name,
                    peer.clone(),
                    WirePurpose::Friend,
                    self.internal.clone(),
                );
                if let Some(old) = self.friend_links.insert(peer.clone(), link) {
                    old.connection.close(4u32.into(), b"replaced");
                }
                self.approved_friends.insert(peer.clone());
                if let Some(approved) = approved {
                    self.emit(NetworkEvent::FriendApproved(approved));
                }
                self.emit(NetworkEvent::FriendUpdated(summary.clone()));
            }
            community_purpose @ WirePurpose::Community(_) => {
                let link = make_link(
                    connection,
                    name,
                    peer.clone(),
                    community_purpose,
                    self.internal.clone(),
                );
                if let Some((_, old)) = self.community_host.replace((peer.clone(), link)) {
                    old.connection.close(4u32.into(), b"replaced");
                }
                if let Some(snapshot) = community.filter(valid_snapshot) {
                    self.joined_community = Some(snapshot.clone());
                    self.emit(NetworkEvent::CommunityUpdated(snapshot));
                }
            }
        }
        self.emit(NetworkEvent::Connected { peer: summary });
    }

    fn is_known_link(&self, peer: &PeerId, purpose: &WirePurpose) -> bool {
        match purpose {
            WirePurpose::Friend => self.friend_links.contains_key(peer),
            WirePurpose::Community(_) => {
                self.community_links.contains_key(peer)
                    || self
                        .community_host
                        .as_ref()
                        .is_some_and(|(id, _)| id == peer)
            }
        }
    }

    fn is_current_link(&self, peer: &PeerId, purpose: &WirePurpose, stable_id: usize) -> bool {
        match purpose {
            WirePurpose::Friend => self
                .friend_links
                .get(peer)
                .is_some_and(|l| l.stable_id == stable_id),
            WirePurpose::Community(_) => {
                self.community_links
                    .get(peer)
                    .is_some_and(|l| l.stable_id == stable_id)
                    || self
                        .community_host
                        .as_ref()
                        .is_some_and(|(id, l)| id == peer && l.stable_id == stable_id)
            }
        }
    }

    fn control(&mut self, peer: PeerId, purpose: WirePurpose, control: WireControl) {
        match control {
            WireControl::Chat(mut chat) => self.incoming_chat(peer, purpose, &mut chat),
            WireControl::Ack {
                message_id,
                conversation,
            } => {
                if self
                    .pending
                    .get(&message_id)
                    .is_some_and(|p| p.peer == peer && p.conversation == conversation)
                {
                    self.pending.remove(&message_id);
                    self.emit(NetworkEvent::MessageAcknowledged { message_id });
                }
            }
            WireControl::Community(snapshot) => {
                if matches!(purpose, WirePurpose::Community(_))
                    && self
                        .community_host
                        .as_ref()
                        .is_some_and(|(id, _)| id == &peer)
                    && valid_snapshot(&snapshot)
                {
                    self.joined_community = Some(snapshot.clone());
                    self.emit(NetworkEvent::CommunityUpdated(snapshot));
                }
            }
            WireControl::Nickname(name) => {
                if valid_name(&name) {
                    self.rename_peer(&peer, name);
                }
            }
            WireControl::VoiceJoin {
                conversation,
                muted,
                deafened,
            } => self.remote_voice_join(peer, purpose, conversation, muted, deafened),
            WireControl::VoiceLeave => {
                self.voice_states.remove(&peer);
                self.voice_rooms.remove(&peer);
                self.remote_direct_voice.remove(&peer);
                if self.hosted_community.is_some() {
                    self.broadcast_voice_state();
                }
                self.emit_voice_state();
            }
            WireControl::VoiceState {
                conversation,
                participants,
            } => {
                if self
                    .community_host
                    .as_ref()
                    .is_some_and(|(id, _)| id == &peer)
                    && conversation.as_ref() == self.current_voice.as_ref()
                    && valid_voice_state(&conversation, &participants)
                {
                    self.guest_voice_states = participants;
                    self.emit_voice_state();
                }
            }
        }
    }

    fn incoming_chat(&mut self, peer: PeerId, purpose: WirePurpose, chat: &mut ChatMessage) {
        match purpose {
            WirePurpose::Friend => {
                // A direct peer owns this connection, so its authenticated transport
                // identity—not the client-provided frame fields—defines the sender.
                chat.sender = peer.clone();
                chat.sender_name = self.peer_name(&peer);
                chat.conversation = ConversationId::Direct(peer.clone());
                self.emit(NetworkEvent::MessageReceived(chat.clone()));
                if let Some(link) = self.friend_links.get(&peer) {
                    let _ = queue_control(
                        link,
                        WireControl::Ack {
                            message_id: chat.id.clone(),
                            conversation: ConversationId::Direct(self.identity.peer_id().clone()),
                        },
                        None,
                    );
                }
            }
            WirePurpose::Community(community_id) if self.hosted_community.is_some() => {
                // A member speaks directly to the host. Replace untrusted wire
                // attribution before relaying to the other authenticated members.
                chat.sender = peer.clone();
                chat.sender_name = self.peer_name(&peer);
                let Some(local) = self.hosted_community.as_ref() else {
                    return;
                };
                let ConversationId::Channel { community, channel } = &chat.conversation else {
                    return;
                };
                if *community != community_id
                    || local.id != *community
                    || !local
                        .channels
                        .iter()
                        .any(|c| c.id == *channel && c.kind == ChannelKind::Text)
                {
                    return;
                }
                self.emit(NetworkEvent::MessageReceived(chat.clone()));
                self.broadcast_community(WireControl::Chat(chat.clone()), Some(&peer));
                if let Some(link) = self.community_links.get(&peer) {
                    let _ = queue_control(
                        link,
                        WireControl::Ack {
                            message_id: chat.id.clone(),
                            conversation: chat.conversation.clone(),
                        },
                        None,
                    );
                }
            }
            WirePurpose::Community(community_id) => {
                let Some((host, _)) = &self.community_host else {
                    return;
                };
                let Some(local) = self.joined_community.as_ref() else {
                    return;
                };
                let ConversationId::Channel { community, channel } = &chat.conversation else {
                    return;
                };
                if &peer != host
                    || local.id != community_id
                    || local.id != *community
                    || !local
                        .channels
                        .iter()
                        .any(|c| c.id == *channel && c.kind == ChannelKind::Text)
                    || !local
                        .members
                        .iter()
                        .any(|m| m.id == chat.sender && m.name == chat.sender_name)
                {
                    return;
                }
                self.emit(NetworkEvent::MessageReceived(chat.clone()));
            }
        }
    }

    fn remote_voice_join(
        &mut self,
        peer: PeerId,
        purpose: WirePurpose,
        conversation: ConversationId,
        muted: bool,
        deafened: bool,
    ) {
        match purpose {
            WirePurpose::Friend => {
                if conversation != ConversationId::Direct(self.identity.peer_id().clone()) {
                    return;
                }
                self.remote_direct_voice
                    .insert(peer.clone(), ConversationId::Direct(peer.clone()));
                self.voice_states.insert(
                    peer.clone(),
                    VoiceParticipant {
                        peer,
                        muted,
                        deafened,
                    },
                );
                self.emit_voice_state();
            }
            WirePurpose::Community(id) => {
                let Some(local) = &self.hosted_community else {
                    return;
                };
                let ConversationId::Channel { community, channel } = &conversation else {
                    return;
                };
                if *community != id
                    || local.id != *community
                    || !local
                        .channels
                        .iter()
                        .any(|c| c.id == *channel && c.kind == ChannelKind::Voice)
                {
                    return;
                }
                self.voice_rooms.insert(peer.clone(), conversation);
                self.voice_states.insert(
                    peer.clone(),
                    VoiceParticipant {
                        peer,
                        muted,
                        deafened,
                    },
                );
                self.broadcast_voice_state();
            }
        }
    }

    fn datagram(&mut self, peer: PeerId, purpose: WirePurpose, mut voice: WireVoice) {
        if voice.opus.is_empty() || voice.opus.len() > MAX_DATAGRAM {
            return;
        }
        match purpose {
            WirePurpose::Friend => {
                let expected = ConversationId::Direct(peer.clone());
                if self.deafened
                    || self.current_voice.as_ref() != Some(&expected)
                    || !self.remote_direct_voice.contains_key(&peer)
                {
                    return;
                }
                let _ = self.voice.try_send(ReceivedVoice {
                    peer,
                    stream_id: voice.stream_id,
                    sequence: voice.sequence,
                    opus: voice.opus,
                });
            }
            WirePurpose::Community(id) if self.hosted_community.is_some() => {
                let ConversationId::Channel { community, .. } = &voice.conversation else {
                    return;
                };
                if *community != id
                    || self.voice_rooms.get(&peer) != Some(&voice.conversation)
                    || voice.sender.is_some()
                {
                    return;
                }
                if !self.deafened && self.current_voice.as_ref() == Some(&voice.conversation) {
                    let _ = self.voice.try_send(ReceivedVoice {
                        peer: peer.clone(),
                        stream_id: voice.stream_id,
                        sequence: voice.sequence,
                        opus: voice.opus.clone(),
                    });
                }
                voice.sender = Some(peer.clone());
                self.broadcast_voice_datagram(&voice, Some(&peer));
            }
            WirePurpose::Community(_) => {
                if self.deafened
                    || !self
                        .community_host
                        .as_ref()
                        .is_some_and(|(id, _)| id == &peer)
                    || self.current_voice.as_ref() != Some(&voice.conversation)
                {
                    return;
                }
                let Some(sender) = voice.sender else {
                    return;
                };
                if !self
                    .guest_voice_states
                    .iter()
                    .any(|participant| participant.peer == sender)
                {
                    return;
                }
                let _ = self.voice.try_send(ReceivedVoice {
                    peer: sender,
                    stream_id: voice.stream_id,
                    sequence: voice.sequence,
                    opus: voice.opus,
                });
            }
        }
    }

    fn closed(&mut self, peer: PeerId, purpose: WirePurpose, reason: String) {
        match purpose {
            WirePurpose::Friend => {
                let left_active_direct = matches!(
                    self.current_voice.as_ref(),
                    Some(ConversationId::Direct(active_peer)) if active_peer == &peer
                );
                let name = self.peer_name(&peer);
                self.friend_links.remove(&peer);
                self.emit(NetworkEvent::FriendUpdated(PeerSummary {
                    id: peer.clone(),
                    name,
                    online: false,
                }));
                if left_active_direct {
                    self.clear_local_voice_after_disconnect();
                }
            }
            WirePurpose::Community(community_id) => {
                let left_joined_host = self
                    .community_host
                    .as_ref()
                    .is_some_and(|(id, _)| id == &peer)
                    && matches!(
                        self.current_voice.as_ref(),
                        Some(ConversationId::Channel { community, .. }) if community == &community_id
                    );
                self.community_links.remove(&peer);
                if self
                    .community_host
                    .as_ref()
                    .is_some_and(|(id, _)| id == &peer)
                {
                    self.community_host = None;
                    self.joined_community = None;
                }
                self.voice_rooms.remove(&peer);
                self.voice_states.remove(&peer);
                self.emit_community();
                if self.hosted_community.is_some() {
                    // A close can arrive without a reliable VoiceLeave. The host
                    // broadcasts the updated room state so every remaining member
                    // removes the departed participant.
                    self.broadcast_voice_state();
                }
                if left_joined_host {
                    self.clear_local_voice_after_disconnect();
                }
            }
        }
        self.voice_states.remove(&peer);
        self.emit(NetworkEvent::Disconnected {
            peer: Some(peer),
            reason,
        });
    }

    fn clear_local_voice_after_disconnect(&mut self) {
        if self.current_voice.take().is_some() {
            self.guest_voice_states.clear();
            self.voice_states.remove(self.identity.peer_id());
            self.emit_voice_state();
        }
    }

    fn rename_peer(&mut self, peer: &PeerId, name: String) {
        if let Some(link) = self.friend_links.get_mut(peer) {
            link.name = name.clone();
            self.emit(NetworkEvent::FriendUpdated(PeerSummary {
                id: peer.clone(),
                name: name.clone(),
                online: true,
            }));
        }
        if let Some(link) = self.community_links.get_mut(peer) {
            link.name = name.clone();
            self.emit_community();
        }
        if let Some((id, link)) = self.community_host.as_mut()
            && id == peer
        {
            link.name = name;
        }
    }

    fn peer_name(&self, peer: &PeerId) -> String {
        self.friend_links
            .get(peer)
            .or_else(|| self.community_links.get(peer))
            .map(|l| l.name.clone())
            .or_else(|| {
                self.community_host
                    .as_ref()
                    .filter(|(id, _)| id == peer)
                    .map(|(_, l)| l.name.clone())
            })
            .unwrap_or_else(|| "Peer".into())
    }

    fn community_snapshot(&self) -> Option<CommunitySnapshot> {
        self.hosted_community.as_ref().map(|c| {
            let mut c = c.clone();
            c.members = std::iter::once(PeerSummary {
                id: self.identity.peer_id().clone(),
                name: self.nickname.clone(),
                online: true,
            })
            .chain(self.community_links.iter().map(|(id, l)| PeerSummary {
                id: id.clone(),
                name: l.name.clone(),
                online: true,
            }))
            .collect();
            c
        })
    }

    fn emit_hosted_state(&self) {
        if let Some(community) = &self.hosted_community {
            self.emit(NetworkEvent::HostedCommunityUpdated(CommunityDefinition {
                id: community.id.clone(),
                name: community.name.clone(),
                channels: community.channels.clone(),
                banned_peers: self.kicked.iter().cloned().collect(),
            }));
        }
    }

    fn participants_for(&self, room: &ConversationId) -> Vec<VoiceParticipant> {
        if matches!(room, ConversationId::Channel { .. })
            && self.community_host.is_some()
            && self.current_voice.as_ref() == Some(room)
        {
            // Guests receive the room roster from their host. Only the host
            // has the authoritative peer-to-room lookup in voice_rooms.
            let me = self.identity.peer_id();
            let mut roster = self.guest_voice_states.clone();
            if let Some(local) = self.voice_states.get(me) {
                if let Some(slot) = roster
                    .iter_mut()
                    .find(|participant| &participant.peer == me)
                {
                    *slot = local.clone();
                } else if roster.len() < MAX_PEOPLE {
                    roster.push(local.clone());
                }
            }
            return roster;
        }
        self.voice_states
            .values()
            .filter(|participant| {
                if participant.peer == *self.identity.peer_id() {
                    return self.current_voice.as_ref() == Some(room);
                }
                match room {
                    ConversationId::Direct(_) => {
                        self.remote_direct_voice.get(&participant.peer) == Some(room)
                    }
                    ConversationId::Channel { .. } => {
                        self.voice_rooms.get(&participant.peer) == Some(room)
                    }
                }
            })
            .cloned()
            .collect()
    }

    fn emit_community(&self) {
        if let Some(snapshot) = self.community_snapshot() {
            self.emit(NetworkEvent::CommunityUpdated(snapshot.clone()));
            self.broadcast_community(WireControl::Community(snapshot), None);
        }
    }
    fn broadcast_community(&self, control: WireControl, except: Option<&PeerId>) {
        for (peer, link) in &self.community_links {
            if Some(peer) != except {
                let _ = queue_control(link, control.clone(), None);
            }
        }
    }
    fn broadcast_voice_datagram(&self, voice: &WireVoice, except: Option<&PeerId>) {
        for (peer, link) in &self.community_links {
            if Some(peer) != except && self.voice_rooms.get(peer) == Some(&voice.conversation) {
                send_datagram(&link.connection, voice);
            }
        }
    }
    fn broadcast_voice_state(&self) {
        for (peer, link) in &self.community_links {
            let conversation = self.voice_rooms.get(peer).cloned();
            let participants = conversation
                .as_ref()
                .map(|room| self.participants_for(room))
                .unwrap_or_default();
            let _ = queue_control(
                link,
                WireControl::VoiceState {
                    conversation,
                    participants,
                },
                None,
            );
        }
        self.emit_voice_state();
    }
    fn emit_voice_state(&self) {
        let participants = self
            .current_voice
            .as_ref()
            .map(|room| self.participants_for(room))
            .unwrap_or_default();
        self.emit(NetworkEvent::VoiceStateChanged {
            conversation: self.current_voice.clone(),
            participants,
        });
    }

    async fn disconnect(&mut self, reason: &str) {
        if !self.online {
            return;
        }
        self.leave_voice();
        for link in self
            .friend_links
            .values()
            .chain(self.community_links.values())
            .map(|l| &l.connection)
            .chain(self.community_host.iter().map(|(_, l)| &l.connection))
        {
            link.close(0u32.into(), reason.as_bytes());
        }
        self.friend_links.clear();
        self.community_links.clear();
        self.community_host = None;
        self.pending.clear();
        self.voice_states.clear();
        self.guest_voice_states.clear();
        self.voice_rooms.clear();
        self.remote_direct_voice.clear();
        self.capabilities.clear();
        self.friend_invite = None;
        self.community_invite = None;
        self.advertised = None;
        self.online = false;
        self.endpoint.close(0u32.into(), reason.as_bytes());
        self.emit(NetworkEvent::Offline {
            reason: reason.into(),
        });
        self.emit(NetworkEvent::Disconnected {
            peer: None,
            reason: reason.into(),
        });
    }
}

fn valid_name(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= MAX_NAME
}

fn capability_is_live(capability: &Capability) -> bool {
    capability.expires > Instant::now()
}

fn valid_peer_id(peer: &PeerId) -> bool {
    peer.0.len() == 64 && peer.0.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn valid_snapshot(snapshot: &CommunitySnapshot) -> bool {
    if !valid_name(&snapshot.name)
        || uuid::Uuid::parse_str(&snapshot.id.0).is_err()
        || !valid_peer_id(&snapshot.owner)
        || snapshot.channels.len() > MAX_CHANNELS
        || snapshot.members.len() > MAX_PEOPLE
    {
        return false;
    }
    let mut channels = HashSet::new();
    if snapshot.channels.iter().any(|channel| {
        !valid_name(&channel.name)
            || uuid::Uuid::parse_str(&channel.id.0).is_err()
            || !channels.insert(channel.id.clone())
    }) {
        return false;
    }
    let mut members = HashSet::new();
    snapshot.members.iter().all(|member| {
        valid_name(&member.name) && valid_peer_id(&member.id) && members.insert(member.id.clone())
    })
}

fn valid_voice_state(
    conversation: &Option<ConversationId>,
    participants: &[VoiceParticipant],
) -> bool {
    let Some(ConversationId::Channel { community, channel }) = conversation else {
        return participants.is_empty();
    };
    if uuid::Uuid::parse_str(&community.0).is_err()
        || uuid::Uuid::parse_str(&channel.0).is_err()
        || participants.len() > MAX_PEOPLE
    {
        return false;
    }
    let mut peers = HashSet::new();
    participants.iter().all(|participant| {
        valid_peer_id(&participant.peer) && peers.insert(participant.peer.clone())
    })
}

fn encode_peer(peer: &PeerId, output: &mut Vec<u8>) -> Result<()> {
    let bytes = hex::decode(&peer.0).context("invalid peer id in voice datagram")?;
    if bytes.len() != 32 {
        bail!("invalid peer id in voice datagram");
    }
    output.extend_from_slice(&bytes);
    Ok(())
}

fn decode_peer(input: &[u8], offset: &mut usize) -> Result<PeerId> {
    let bytes = take(input, offset, 32)?;
    Ok(PeerId(hex::encode(bytes)))
}

fn encode_uuid(id: &str, output: &mut Vec<u8>) -> Result<()> {
    output.extend_from_slice(
        uuid::Uuid::parse_str(id)
            .context("invalid UUID in voice datagram")?
            .as_bytes(),
    );
    Ok(())
}

fn decode_uuid(input: &[u8], offset: &mut usize) -> Result<String> {
    Ok(uuid::Uuid::from_slice(take(input, offset, 16)?)
        .context("invalid UUID in voice datagram")?
        .to_string())
}

fn take<'a>(input: &'a [u8], offset: &mut usize, count: usize) -> Result<&'a [u8]> {
    let end = offset
        .checked_add(count)
        .context("voice datagram length overflow")?;
    let bytes = input
        .get(*offset..end)
        .context("truncated voice datagram")?;
    *offset = end;
    Ok(bytes)
}

fn encode_voice(voice: &WireVoice) -> Result<Vec<u8>> {
    if voice.opus.is_empty() || voice.opus.len() > MAX_DATAGRAM {
        bail!("invalid opus payload length");
    }
    let mut encoded = Vec::with_capacity(64 + voice.opus.len());
    encoded.push(1);
    match &voice.conversation {
        ConversationId::Direct(peer) => {
            encoded.push(0);
            encode_peer(peer, &mut encoded)?;
        }
        ConversationId::Channel { community, channel } => {
            encoded.push(1);
            encode_uuid(&community.0, &mut encoded)?;
            encode_uuid(&channel.0, &mut encoded)?;
        }
    }
    match &voice.sender {
        Some(sender) => {
            encoded.push(1);
            encode_peer(sender, &mut encoded)?;
        }
        None => encoded.push(0),
    }
    encoded.extend_from_slice(&voice.stream_id.to_be_bytes());
    encoded.extend_from_slice(&voice.sequence.to_be_bytes());
    encoded.extend_from_slice(&(voice.opus.len() as u16).to_be_bytes());
    encoded.extend_from_slice(&voice.opus);
    if encoded.len() > MAX_DATAGRAM {
        bail!("voice datagram exceeds 1000 bytes");
    }
    Ok(encoded)
}

fn decode_voice(input: &[u8]) -> Result<WireVoice> {
    if input.len() > MAX_DATAGRAM || input.len() < 2 {
        bail!("invalid voice datagram length");
    }
    let mut offset = 0;
    if take(input, &mut offset, 1)?[0] != 1 {
        bail!("unsupported voice datagram version");
    }
    let conversation = match take(input, &mut offset, 1)?[0] {
        0 => ConversationId::Direct(decode_peer(input, &mut offset)?),
        1 => ConversationId::Channel {
            community: CommunityId(decode_uuid(input, &mut offset)?),
            channel: ChannelId(decode_uuid(input, &mut offset)?),
        },
        _ => bail!("invalid voice conversation kind"),
    };
    let sender = match take(input, &mut offset, 1)?[0] {
        0 => None,
        1 => Some(decode_peer(input, &mut offset)?),
        _ => bail!("invalid voice sender flag"),
    };
    let stream_id = u64::from_be_bytes(
        take(input, &mut offset, 8)?
            .try_into()
            .expect("fixed stream id length"),
    );
    let sequence = u32::from_be_bytes(
        take(input, &mut offset, 4)?
            .try_into()
            .expect("fixed sequence length"),
    );
    let opus_len = u16::from_be_bytes(
        take(input, &mut offset, 2)?
            .try_into()
            .expect("fixed opus length"),
    ) as usize;
    if opus_len == 0 || opus_len > MAX_DATAGRAM || input.len() != offset + opus_len {
        bail!("invalid voice payload length");
    }
    let opus = take(input, &mut offset, opus_len)?.to_vec();
    Ok(WireVoice {
        conversation,
        sender,
        stream_id,
        sequence,
        opus,
    })
}

fn queue_control(
    link: &Link,
    control: WireControl,
    message_id: Option<MessageId>,
) -> std::result::Result<(), String> {
    link.writer
        .try_send(OutboundControl {
            control,
            message_id,
        })
        .map_err(|error| match error {
            mpsc::error::TrySendError::Full(_) => "control queue is full".into(),
            mpsc::error::TrySendError::Closed(_) => "connection control writer is closed".into(),
        })
}

fn make_link(
    connection: Connection,
    name: String,
    peer: PeerId,
    purpose: WirePurpose,
    internal: mpsc::Sender<Internal>,
) -> Link {
    let stable_id = connection.stable_id();
    let (writer, mut controls) = mpsc::channel::<OutboundControl>(64);
    let writer_connection = connection.clone();
    tokio::spawn(async move {
        while let Some(outbound) = controls.recv().await {
            let result: Result<()> = async {
                let mut stream = timeout(Duration::from_secs(5), writer_connection.open_uni())
                    .await
                    .context("open control stream timed out")??;
                timeout(
                    Duration::from_secs(5),
                    write_wire(&mut stream, &outbound.control),
                )
                .await
                .context("control write timed out")??;
                stream.finish().context("finish control stream")?;
                Ok(())
            }
            .await;
            if let Err(error) = result {
                let _ = internal
                    .send(Internal::SendFailed {
                        peer: peer.clone(),
                        purpose: purpose.clone(),
                        stable_id,
                        message_id: outbound.message_id,
                        reason: format!("send failed: {error:#}"),
                    })
                    .await;
                break;
            }
        }
    });
    Link {
        connection,
        stable_id,
        name,
        writer,
    }
}

async fn accept_loop(
    endpoint: Endpoint,
    internal: mpsc::Sender<Internal>,
    admission_slots: Arc<Semaphore>,
) {
    while let Some(incoming) = endpoint.accept().await {
        let permit = match admission_slots.clone().acquire_owned().await {
            Ok(p) => p,
            Err(_) => break,
        };
        let internal = internal.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let result: Result<()> = async {
                let connection = timeout(ADMISSION_TIMEOUT, incoming)
                    .await
                    .context("TLS handshake timed out")??;
                let peer = peer_id_from_connection(&connection)?;
                let (mut send, mut recv) = timeout(ADMISSION_TIMEOUT, connection.accept_bi())
                    .await
                    .context("admission timed out")??;
                let hello: AdmissionHello = timeout(ADMISSION_TIMEOUT, read_wire(&mut recv))
                    .await
                    .context("admission read timed out")??;
                let purpose = hello.purpose.clone();
                let (reply_tx, reply_rx) = oneshot::channel();
                internal
                    .send(Internal::Admission {
                        connection: connection.clone(),
                        peer: peer.clone(),
                        hello,
                        reply: reply_tx,
                    })
                    .await?;
                match timeout(ADMISSION_TIMEOUT, reply_rx)
                    .await
                    .context("admission decision timed out")??
                {
                    Ok((server_peer, community)) => {
                        timeout(
                            ADMISSION_TIMEOUT,
                            write_wire(
                                &mut send,
                                &AdmissionResponse::Accepted {
                                    peer: server_peer,
                                    community,
                                },
                            ),
                        )
                        .await
                        .context("admission write timed out")??;
                        send.finish()?;
                        spawn_readers(connection, peer, purpose, internal.clone());
                    }
                    Err(reason) => {
                        timeout(
                            ADMISSION_TIMEOUT,
                            write_wire(&mut send, &AdmissionResponse::Rejected(reason)),
                        )
                        .await
                        .context("admission rejection write timed out")??;
                        send.finish()?;
                    }
                }
                Ok(())
            }
            .await;
            if let Err(error) = result {
                let _ = internal
                    .send(Internal::ConnectFailed {
                        attempt: None,
                        reason: format!("incoming connection rejected: {error:#}"),
                    })
                    .await;
            }
        });
    }
}

#[allow(clippy::too_many_arguments)]
async fn connect_outbound(
    endpoint: Endpoint,
    identity: Identity,
    address: SocketAddr,
    pin: [u8; 32],
    invite: Invite,
    nickname: String,
    internal: mpsc::Sender<Internal>,
    attempt: u64,
) -> Result<()> {
    let config = client_config(&identity, pin)?;
    let connection = timeout(
        ADMISSION_TIMEOUT,
        endpoint.connect_with(config, address, "thiscord.local")?,
    )
    .await
    .context("TLS handshake timed out")??;
    let actual_peer = peer_id_from_connection(&connection)?;
    if actual_peer.0 != invite.certificate_sha256 {
        bail!("connected certificate does not match invite identity");
    }
    let purpose: WirePurpose = (&invite.purpose).into();
    let approved = if purpose == WirePurpose::Friend {
        Some(ApprovedFriend {
            peer: actual_peer.clone(),
            name: String::new(),
            endpoint: invite.endpoint.clone(),
            certificate_sha256: invite.certificate_sha256.clone(),
        })
    } else {
        None
    };
    let (mut send, mut recv) = timeout(ADMISSION_TIMEOUT, connection.open_bi())
        .await
        .context("open admission stream timed out")??;
    timeout(
        ADMISSION_TIMEOUT,
        write_wire(
            &mut send,
            &AdmissionHello {
                token: invite.token,
                purpose: purpose.clone(),
                nickname,
            },
        ),
    )
    .await
    .context("admission write timed out")??;
    send.finish()?;
    let response: AdmissionResponse = timeout(ADMISSION_TIMEOUT, read_wire(&mut recv))
        .await
        .context("admission response timed out")??;
    match response {
        AdmissionResponse::Accepted {
            mut peer,
            community,
        } => {
            peer.id = actual_peer.clone();
            let approved = approved.map(|mut value| {
                value.name = peer.name.clone();
                value
            });
            internal
                .send(Internal::Connected {
                    connection: connection.clone(),
                    peer: actual_peer.clone(),
                    name: peer.name,
                    purpose: purpose.clone(),
                    community,
                    approved,
                    attempt,
                })
                .await?;
            spawn_readers(connection, actual_peer, purpose, internal);
            Ok(())
        }
        AdmissionResponse::Rejected(reason) => bail!("admission rejected: {reason}"),
    }
}

fn spawn_readers(
    connection: Connection,
    peer: PeerId,
    purpose: WirePurpose,
    internal: mpsc::Sender<Internal>,
) {
    let stable_id = connection.stable_id();
    let control_conn = connection.clone();
    let control_peer = peer.clone();
    let control_purpose = purpose.clone();
    let control_tx = internal.clone();
    tokio::spawn(async move {
        let mut window = Instant::now();
        let mut count = 0u32;
        loop {
            let result: Result<WireControl> = async {
                let mut stream = control_conn.accept_uni().await?;
                read_wire(&mut stream).await
            }
            .await;
            match result {
                Ok(control) => {
                    if window.elapsed() >= Duration::from_secs(10) {
                        window = Instant::now();
                        count = 0;
                    }
                    count += 1;
                    if count > 200 {
                        control_conn.close(3u32.into(), b"control rate exceeded");
                        break;
                    }
                    if control_tx
                        .send(Internal::Control {
                            peer: control_peer.clone(),
                            purpose: control_purpose.clone(),
                            stable_id,
                            control,
                        })
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                Err(e) => {
                    let _ = control_tx
                        .send(Internal::Closed {
                            peer: control_peer,
                            purpose: control_purpose,
                            stable_id,
                            reason: e.to_string(),
                        })
                        .await;
                    break;
                }
            }
        }
    });
    tokio::spawn(async move {
        let mut window = Instant::now();
        let mut count = 0u32;
        while let Ok(data) = connection.read_datagram().await {
            if data.len() > MAX_DATAGRAM + 512 {
                continue;
            }
            if window.elapsed() >= Duration::from_secs(1) {
                window = Instant::now();
                count = 0;
            }
            count += 1;
            if count > 200 {
                continue;
            }
            if let Ok(voice) = decode_voice(&data) {
                let _ = internal.try_send(Internal::Datagram {
                    peer: peer.clone(),
                    purpose: purpose.clone(),
                    stable_id,
                    voice,
                });
            }
        }
    });
}

fn send_datagram(connection: &Connection, voice: &WireVoice) {
    if let Ok(encoded) = encode_voice(voice) {
        let _ = connection.send_datagram(encoded.into());
    }
}

async fn write_wire<T: Serialize>(stream: &mut SendStream, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    if bytes.len() > MAX_CONTROL {
        bail!("control frame exceeds 16 KiB");
    }
    stream.write_all(&bytes).await?;
    Ok(())
}

async fn read_wire<T: for<'de> Deserialize<'de>>(stream: &mut RecvStream) -> Result<T> {
    let bytes = stream
        .read_to_end(MAX_CONTROL)
        .await
        .context("control frame exceeds 16 KiB or stream failed")?;
    serde_json::from_slice(&bytes).context("malformed control frame")
}

fn peer_id_from_connection(connection: &Connection) -> Result<PeerId> {
    let identity = connection
        .peer_identity()
        .context("peer did not present a certificate")?;
    let certs = identity
        .downcast::<Vec<CertificateDer<'static>>>()
        .map_err(|_| anyhow!("unexpected peer identity type"))?;
    let cert = certs.first().context("peer certificate chain is empty")?;
    Ok(PeerId(hex::encode(Sha256::digest(cert.as_ref()))))
}

fn tls_provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn server_config(identity: &Identity) -> Result<quinn::ServerConfig> {
    let provider = tls_provider();
    let verifier = Arc::new(AnyPossessedClientCert {
        provider: provider.clone(),
        hints: Vec::new(),
    });
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(verifier)
        .with_single_cert(
            vec![CertificateDer::from(identity.certificate_der().to_vec())],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
                identity.private_key_der().to_vec(),
            )),
        )?;
    tls.alpn_protocols = vec![ALPN.to_vec()];
    let mut config = quinn::ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls)?));
    configure_transport(
        Arc::get_mut(&mut config.transport).expect("new transport config is unique"),
    );
    Ok(config)
}

fn client_config(identity: &Identity, pin: [u8; 32]) -> Result<quinn::ClientConfig> {
    let provider = tls_provider();
    let verifier = Arc::new(PinnedServerCert {
        pin,
        provider: provider.clone(),
    });
    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(
            vec![CertificateDer::from(identity.certificate_der().to_vec())],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
                identity.private_key_der().to_vec(),
            )),
        )?;
    tls.alpn_protocols = vec![ALPN.to_vec()];
    let mut config = quinn::ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls)?));
    let mut transport = quinn::TransportConfig::default();
    configure_transport(&mut transport);
    config.transport_config(Arc::new(transport));
    Ok(config)
}

fn configure_transport(config: &mut quinn::TransportConfig) {
    config.max_concurrent_bidi_streams(16u32.into());
    config.max_concurrent_uni_streams(32u32.into());
    config.max_idle_timeout(Some(
        quinn::IdleTimeout::try_from(Duration::from_secs(30)).expect("valid idle timeout"),
    ));
    config.keep_alive_interval(Some(Duration::from_secs(10)));
    config.datagram_receive_buffer_size(Some(64 * 1024));
    config.datagram_send_buffer_size(64 * 1024);
}

#[derive(Debug)]
struct PinnedServerCert {
    pin: [u8; 32],
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinnedServerCert {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        if Sha256::digest(end_entity.as_ref()).as_slice() != self.pin {
            return Err(rustls::Error::General(
                "server certificate fingerprint does not match invite".into(),
            ));
        }
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[derive(Debug)]
struct AnyPossessedClientCert {
    provider: Arc<CryptoProvider>,
    hints: Vec<DistinguishedName>,
}

impl ClientCertVerifier for AnyPossessedClientCert {
    fn offer_client_auth(&self) -> bool {
        true
    }
    fn client_auth_mandatory(&self) -> bool {
        true
    }
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &self.hints
    }
    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> std::result::Result<ClientCertVerified, rustls::Error> {
        if end_entity.is_empty() || !intermediates.is_empty() {
            return Err(rustls::Error::General(
                "a single client identity certificate is required".into(),
            ));
        }
        Ok(ClientCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invite_round_trip_and_purpose() {
        use base64::Engine as _;
        let invite = Invite {
            version: 2,
            endpoint: "127.0.0.1:7462".into(),
            certificate_sha256: "ab".repeat(32),
            token: base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([1u8; 32]),
            purpose: InvitePurpose::Friend,
        };
        assert_eq!(Invite::decode(&invite.encode().unwrap()).unwrap(), invite);
    }

    #[test]
    fn bounds_are_utf8_bytes() {
        assert!(valid_name(&"é".repeat(32)));
        assert!(!valid_name(&"é".repeat(33)));
    }

    #[test]
    fn expired_capability_is_not_live() {
        let expired = Capability {
            purpose: WirePurpose::Friend,
            expires: Instant::now() - Duration::from_millis(1),
        };
        assert!(!capability_is_live(&expired));
    }

    #[test]
    fn compact_voice_codec_has_fixed_bounds_and_round_trips() {
        let voice = WireVoice {
            conversation: ConversationId::Channel {
                community: CommunityId::new(),
                channel: ChannelId::new(),
            },
            sender: Some(PeerId("ab".repeat(32))),
            stream_id: 7,
            sequence: 11,
            opus: vec![1, 2, 3, 4],
        };
        let encoded = encode_voice(&voice).expect("encode compact voice");
        assert!(encoded.len() <= MAX_DATAGRAM);
        let decoded = decode_voice(&encoded).expect("decode compact voice");
        assert_eq!(decoded.conversation, voice.conversation);
        assert_eq!(decoded.sender, voice.sender);
        assert_eq!(decoded.stream_id, voice.stream_id);
        assert_eq!(decoded.sequence, voice.sequence);
        assert_eq!(decoded.opus, voice.opus);
        assert!(decode_voice(&vec![0; MAX_DATAGRAM + 1]).is_err());
    }
}
