use serde::{Deserialize, Serialize};
use std::{fmt, net::SocketAddr, str::FromStr};
use uuid::Uuid;

/// Keep invitation parsing bounded before base64 decoding can allocate.
pub const MAX_INVITE_ENCODED_BYTES: usize = 4 * 1024;
pub const MAX_INVITE_DECODED_BYTES: usize = 2 * 1024;
const CERTIFICATE_SHA256_BYTES: usize = 32;
const INVITE_TOKEN_BYTES: usize = 32;

macro_rules! string_id {
    ($name:ident) => {
        #[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, PartialOrd, Ord)]
        #[serde(transparent)]
        pub struct $name(pub String);

        impl $name {
            pub fn new() -> Self {
                Self(Uuid::new_v4().to_string())
            }
        }
        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
        impl From<String> for $name {
            fn from(value: String) -> Self {
                Self(value)
            }
        }
        impl FromStr for $name {
            type Err = std::convert::Infallible;
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Ok(Self(s.to_owned()))
            }
        }
    };
}

string_id!(CommunityId);
string_id!(ChannelId);
string_id!(MessageId);

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, PartialOrd, Ord)]
#[serde(transparent)]
pub struct PeerId(pub String);
impl fmt::Display for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum InvitePurpose {
    Friend,
    Community { community_id: CommunityId },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Invite {
    pub version: u16,
    pub endpoint: String,
    pub certificate_sha256: String,
    pub token: String,
    pub purpose: InvitePurpose,
}

impl Invite {
    pub fn encode(&self) -> Result<String, serde_json::Error> {
        use base64::Engine as _;
        Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(self)?))
    }

    pub fn decode(value: &str) -> Result<Self, String> {
        use base64::Engine as _;
        if value.is_empty() || value.len() > MAX_INVITE_ENCODED_BYTES {
            return Err("invite encoding is empty or exceeds its size limit".into());
        }
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(value)
            .map_err(|e| format!("invalid invite encoding: {e}"))?;
        if bytes.len() > MAX_INVITE_DECODED_BYTES {
            return Err("decoded invite exceeds its size limit".into());
        }
        let invite: Self =
            serde_json::from_slice(&bytes).map_err(|e| format!("invalid invite: {e}"))?;
        invite.validate()?;
        Ok(invite)
    }

    pub fn validate(&self) -> Result<(), String> {
        use base64::Engine as _;
        if self.version != 2 {
            return Err("unsupported invite version".into());
        }
        parse_reachable_endpoint(&self.endpoint)?;
        let certificate = hex::decode(&self.certificate_sha256)
            .map_err(|_| "invite certificate pin is invalid".to_owned())?;
        if certificate.len() != CERTIFICATE_SHA256_BYTES {
            return Err("invite certificate pin is invalid".into());
        }
        match &self.purpose {
            InvitePurpose::Friend => {}
            InvitePurpose::Community { community_id } => {
                Uuid::parse_str(&community_id.0)
                    .map_err(|_| "invite community id is invalid".to_owned())?;
            }
        }
        // An empty friend token is reserved for an already-approved friend
        // reconnect. Every capability-bearing invite must contain exactly 256
        // bits encoded as unpadded URL-safe base64.
        if self.token.is_empty() && matches!(self.purpose, InvitePurpose::Friend) {
            return Ok(());
        }
        let token = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(&self.token)
            .map_err(|_| "invite token is invalid".to_owned())?;
        if token.len() != INVITE_TOKEN_BYTES {
            return Err("invite token is invalid".into());
        }
        Ok(())
    }
}

/// Parse the only endpoint form ThisCord advertises or dials: a numeric IPv4
/// or bracketed IPv6 socket address with a nonzero UDP port.
pub fn parse_reachable_endpoint(value: &str) -> Result<SocketAddr, String> {
    if value.trim() != value || value.is_empty() {
        return Err("endpoint must be a reachable IP socket address".into());
    }
    let address = value
        .parse::<SocketAddr>()
        .map_err(|_| "endpoint must be a reachable IP socket address".to_owned())?;
    if address.ip().is_unspecified() || address.port() == 0 {
        return Err("endpoint must be a reachable IP socket address".into());
    }
    Ok(address)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_invite() -> Invite {
        use base64::Engine as _;
        Invite {
            version: 2,
            endpoint: "127.0.0.1:7462".into(),
            certificate_sha256: "ab".repeat(CERTIFICATE_SHA256_BYTES),
            token: base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode([7u8; INVITE_TOKEN_BYTES]),
            purpose: InvitePurpose::Community {
                community_id: CommunityId::new(),
            },
        }
    }

    #[test]
    fn invite_decode_enforces_size_and_field_bounds() {
        let invite = valid_invite();
        assert_eq!(
            Invite::decode(&invite.encode().expect("encode")).expect("decode"),
            invite
        );
        assert!(Invite::decode(&"A".repeat(MAX_INVITE_ENCODED_BYTES + 1)).is_err());

        use base64::Engine as _;
        let oversized_json = format!(
            r#"{{\"version\":2,\"endpoint\":\"127.0.0.1:7462\",\"certificate_sha256\":\"{}\",\"token\":\"{}\",\"purpose\":\"Friend\",\"padding\":\"{}\"}}"#,
            "ab".repeat(32),
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([1u8; 32]),
            "x".repeat(MAX_INVITE_DECODED_BYTES)
        );
        let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(oversized_json);
        assert!(encoded.len() <= MAX_INVITE_ENCODED_BYTES);
        assert!(Invite::decode(&encoded).is_err());
    }

    #[test]
    fn invite_decode_rejects_malformed_or_non_numeric_fields() {
        let mut invite = valid_invite();
        invite.endpoint = "chat.example.com:7462".into();
        assert!(Invite::decode(&invite.encode().expect("encode")).is_err());
        invite = valid_invite();
        invite.certificate_sha256 = "00".repeat(31);
        assert!(Invite::decode(&invite.encode().expect("encode")).is_err());
        invite = valid_invite();
        invite.token = "not-base64!".into();
        assert!(Invite::decode(&invite.encode().expect("encode")).is_err());
    }

    #[test]
    fn endpoint_parser_accepts_numeric_v4_and_v6_only() {
        assert!(parse_reachable_endpoint("203.0.113.10:7462").is_ok());
        assert!(parse_reachable_endpoint("[2001:db8::1]:7462").is_ok());
        assert!(parse_reachable_endpoint("chat.example.com:7462").is_err());
        assert!(parse_reachable_endpoint("0.0.0.0:7462").is_err());
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ConversationId {
    Direct(PeerId),
    Channel {
        community: CommunityId,
        channel: ChannelId,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChannelKind {
    Text,
    Voice,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerSummary {
    pub id: PeerId,
    pub name: String,
    pub online: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelSummary {
    pub id: ChannelId,
    pub name: String,
    pub kind: ChannelKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommunitySnapshot {
    pub id: CommunityId,
    pub name: String,
    pub owner: PeerId,
    pub channels: Vec<ChannelSummary>,
    pub members: Vec<PeerSummary>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommunityDefinition {
    pub id: CommunityId,
    pub name: String,
    pub channels: Vec<ChannelSummary>,
    #[serde(default)]
    pub banned_peers: Vec<PeerId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovedFriend {
    pub peer: PeerId,
    pub name: String,
    pub endpoint: String,
    pub certificate_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub id: MessageId,
    pub conversation: ConversationId,
    pub sender: PeerId,
    pub sender_name: String,
    pub text: String,
    pub timestamp_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceFrame {
    pub stream_id: u64,
    pub sequence: u32,
    pub opus: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReceivedVoice {
    pub peer: PeerId,
    pub stream_id: u64,
    pub sequence: u32,
    pub opus: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceParticipant {
    pub peer: PeerId,
    pub muted: bool,
    pub deafened: bool,
}

#[derive(Clone, Debug)]
pub enum NetworkCommand {
    ConfigureEndpoint {
        advertise: String,
        nickname: String,
    },
    Host {
        bind: SocketAddr,
        advertise: String,
        name: String,
    },
    Join {
        invite: String,
        nickname: String,
    },
    ConnectFriend {
        invite: String,
        nickname: String,
    },
    ReconnectFriend {
        friend: ApprovedFriend,
        nickname: String,
    },
    SendMessage {
        message_id: MessageId,
        conversation: ConversationId,
        text: String,
    },
    JoinVoice {
        conversation: ConversationId,
    },
    LeaveVoice,
    SetMuted(bool),
    SetDeafened(bool),
    SendVoice {
        conversation: ConversationId,
        stream_id: u64,
        sequence: u32,
        opus: Vec<u8>,
    },
    CreateChannel {
        name: String,
        kind: ChannelKind,
    },
    Kick {
        peer: PeerId,
    },
    SetNickname(String),
    RefreshInvites,
    RevokeInvites,
    Disconnect,
    Shutdown,
}

#[derive(Clone, Debug)]
pub enum NetworkEvent {
    Listening {
        endpoint: String,
        friend_invite: String,
        community_invite: Option<String>,
    },
    Offline {
        reason: String,
    },
    Connecting,
    Connected {
        peer: PeerSummary,
    },
    Disconnected {
        peer: Option<PeerId>,
        reason: String,
    },
    CommunityUpdated(CommunitySnapshot),
    HostedCommunityUpdated(CommunityDefinition),
    FriendUpdated(PeerSummary),
    FriendApproved(ApprovedFriend),
    MessageReceived(ChatMessage),
    MessageAcknowledged {
        message_id: MessageId,
    },
    MessageFailed {
        message_id: MessageId,
        reason: String,
    },
    VoiceStateChanged {
        conversation: Option<ConversationId>,
        participants: Vec<VoiceParticipant>,
    },
    Error(String),
}
