use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    time::Duration,
};

use opus::{Application, Channels, Encoder};
use thiscord::{
    ChannelKind, CommunitySnapshot, ConversationId, Identity, Invite, MessageId, Network,
    NetworkCommand, NetworkConfig, NetworkEvent, PeerId,
};
#[cfg(windows)]
use thiscord::{LocalProfile, Storage};
use tokio::time::timeout;

const TEST_TIMEOUT: Duration = Duration::from_secs(8);

fn loopback() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)
}

fn spawn(name: &str) -> thiscord::NetworkHandle {
    spawn_at(name, loopback())
}

fn spawn_at(name: &str, bind: SocketAddr) -> thiscord::NetworkHandle {
    Network::spawn(
        Identity::generate().expect("identity"),
        NetworkConfig {
            bind,
            nickname: name.into(),
            ..NetworkConfig::default()
        },
    )
    .expect("network")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dual_stack_host_admits_ipv4_and_ipv6_friends() {
    let wildcard = SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0));
    let mut host = spawn_at("host", wildcard);
    let port = host.local_addr.port();
    for ip in [
        IpAddr::from(Ipv4Addr::LOCALHOST),
        IpAddr::from(Ipv6Addr::LOCALHOST),
    ] {
        let mut friend = spawn_at("friend", wildcard);
        host.commands
            .send(NetworkCommand::ConfigureEndpoint {
                advertise: SocketAddr::new(ip, port).to_string(),
                nickname: "host".into(),
            })
            .await
            .unwrap();
        let friend_invite = loop {
            if let NetworkEvent::Listening { friend_invite, .. } = event(&mut host).await {
                break friend_invite;
            }
        };
        friend
            .commands
            .send(NetworkCommand::ConnectFriend {
                invite: friend_invite,
                nickname: "friend".into(),
            })
            .await
            .unwrap();
        loop {
            match event(&mut friend).await {
                NetworkEvent::Connected { .. } => break,
                NetworkEvent::Error(reason) => panic!("connecting over {ip}: {reason}"),
                _ => {}
            }
        }
    }
}

async fn event(handle: &mut thiscord::NetworkHandle) -> NetworkEvent {
    timeout(TEST_TIMEOUT, handle.events.recv())
        .await
        .expect("network event timed out")
        .expect("network event channel closed")
}

async fn listening(host: &mut thiscord::NetworkHandle) -> (String, Option<String>) {
    let address = host.local_addr;
    host.commands
        .send(NetworkCommand::Host {
            bind: address,
            advertise: address.to_string(),
            name: "test community".into(),
        })
        .await
        .expect("host command");
    loop {
        if let NetworkEvent::Listening {
            friend_invite,
            community_invite,
            ..
        } = event(host).await
        {
            return (friend_invite, community_invite);
        }
    }
}

async fn connected(handle: &mut thiscord::NetworkHandle) -> PeerId {
    loop {
        if let NetworkEvent::Connected { peer } = event(handle).await {
            return peer.id;
        }
    }
}

async fn community_snapshot(handle: &mut thiscord::NetworkHandle) -> CommunitySnapshot {
    loop {
        if let NetworkEvent::CommunityUpdated(snapshot) = event(handle).await {
            return snapshot;
        }
    }
}

async fn local_voice_left(handle: &mut thiscord::NetworkHandle) {
    loop {
        if matches!(
            event(handle).await,
            NetworkEvent::VoiceStateChanged {
                conversation: None,
                ..
            }
        ) {
            return;
        }
    }
}

async fn offline(handle: &mut thiscord::NetworkHandle) {
    loop {
        if matches!(event(handle).await, NetworkEvent::Offline { .. }) {
            return;
        }
    }
}

fn opus_packet() -> Vec<u8> {
    let mut encoder =
        Encoder::new(48_000, Channels::Mono, Application::Voip).expect("opus encoder");
    let mut encoded = [0u8; 512];
    let length = encoder
        .encode_float(&[0.0; 960], &mut encoded)
        .expect("opus encode");
    encoded[..length].to_vec()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn localhost_friend_dm_ack_and_actual_opus_voice() {
    let mut host = spawn("host");
    let mut client = spawn("client");
    let (friend_invite, _) = listening(&mut host).await;
    client
        .commands
        .send(NetworkCommand::ConnectFriend {
            invite: friend_invite,
            nickname: "client".into(),
        })
        .await
        .expect("join command");
    let host_peer = connected(&mut client).await;
    let client_peer = connected(&mut host).await;

    let id = MessageId::new();
    client
        .commands
        .send(NetworkCommand::SendMessage {
            message_id: id.clone(),
            conversation: ConversationId::Direct(host_peer.clone()),
            text: "authenticated delivery".into(),
        })
        .await
        .expect("send command");
    let mut received = false;
    let mut acknowledged = false;
    while !(received && acknowledged) {
        tokio::select! {
            host_event = event(&mut host) => if let NetworkEvent::MessageReceived(message) = host_event { assert_eq!(message.sender, client_peer); assert_eq!(message.text, "authenticated delivery"); received = true; },
            client_event = event(&mut client) => if let NetworkEvent::MessageAcknowledged { message_id } = client_event { assert_eq!(message_id, id); acknowledged = true; },
        }
    }

    host.commands
        .send(NetworkCommand::JoinVoice {
            conversation: ConversationId::Direct(client_peer.clone()),
        })
        .await
        .expect("host voice command");
    client
        .commands
        .send(NetworkCommand::JoinVoice {
            conversation: ConversationId::Direct(host_peer.clone()),
        })
        .await
        .expect("client voice command");
    let mut encoder =
        Encoder::new(48_000, Channels::Mono, Application::Voip).expect("opus encoder");
    let mut encoded = [0u8; 512];
    let length = encoder
        .encode_float(&[0.0; 960], &mut encoded)
        .expect("opus encode");
    client
        .commands
        .send(NetworkCommand::SendVoice {
            conversation: ConversationId::Direct(host_peer),
            stream_id: 41,
            sequence: 7,
            opus: encoded[..length].to_vec(),
        })
        .await
        .expect("voice command");
    let voice = tokio::task::spawn_blocking(move || host.voice_events.recv_timeout(TEST_TIMEOUT))
        .await
        .expect("voice join")
        .expect("voice timeout");
    assert_eq!(voice.peer, client_peer);
    assert_eq!(voice.stream_id, 41);
    assert_eq!(voice.sequence, 7);
    assert_eq!(voice.opus, encoded[..length]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reusable_community_invite_accepts_two_local_peers() {
    let mut host = spawn("host");
    let mut first = spawn("first");
    let mut second = spawn("second");
    let (_, community_invite) = listening(&mut host).await;
    let invite = community_invite.expect("community invite");
    first
        .commands
        .send(NetworkCommand::Join {
            invite: invite.clone(),
            nickname: "first".into(),
        })
        .await
        .expect("first join");
    second
        .commands
        .send(NetworkCommand::Join {
            invite,
            nickname: "second".into(),
        })
        .await
        .expect("second join");
    let first_peer = connected(&mut first).await;
    let second_peer = connected(&mut second).await;
    assert_eq!(
        first_peer, second_peer,
        "both clients connected to the same host identity"
    );
    let mut accepted = 0;
    while accepted < 2 {
        if matches!(event(&mut host).await, NetworkEvent::Connected { .. }) {
            accepted += 1;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn three_peer_community_voice_is_room_scoped_and_host_deafen_only_stops_playback() {
    let mut host = spawn("host");
    let mut first = spawn("first");
    let mut second = spawn("second");
    let (_, community_invite) = listening(&mut host).await;
    let invite = community_invite.expect("community invite");
    let initial = community_snapshot(&mut host).await;
    let room_one_channel = initial
        .channels
        .iter()
        .find(|channel| channel.kind == ChannelKind::Voice)
        .expect("default voice channel")
        .id
        .clone();
    host.commands
        .send(NetworkCommand::CreateChannel {
            name: "other-room".into(),
            kind: ChannelKind::Voice,
        })
        .await
        .expect("second room");
    let updated = community_snapshot(&mut host).await;
    let room_two_channel = updated
        .channels
        .iter()
        .find(|channel| channel.kind == ChannelKind::Voice && channel.id != room_one_channel)
        .expect("second voice channel")
        .id
        .clone();
    let room_one = ConversationId::Channel {
        community: updated.id.clone(),
        channel: room_one_channel,
    };
    let room_two = ConversationId::Channel {
        community: updated.id,
        channel: room_two_channel,
    };

    first
        .commands
        .send(NetworkCommand::Join {
            invite: invite.clone(),
            nickname: "first".into(),
        })
        .await
        .expect("first join");
    second
        .commands
        .send(NetworkCommand::Join {
            invite,
            nickname: "second".into(),
        })
        .await
        .expect("second join");
    let _ = connected(&mut first).await;
    let _ = connected(&mut second).await;
    let mut admitted = 0;
    while admitted < 2 {
        if matches!(event(&mut host).await, NetworkEvent::Connected { .. }) {
            admitted += 1;
        }
    }

    host.commands
        .send(NetworkCommand::JoinVoice {
            conversation: room_one.clone(),
        })
        .await
        .expect("host room one");
    first
        .commands
        .send(NetworkCommand::JoinVoice {
            conversation: room_one.clone(),
        })
        .await
        .expect("first room one");
    second
        .commands
        .send(NetworkCommand::JoinVoice {
            conversation: room_two.clone(),
        })
        .await
        .expect("second room two");
    tokio::time::sleep(Duration::from_millis(200)).await;

    host.commands
        .send(NetworkCommand::SendVoice {
            conversation: room_one.clone(),
            stream_id: 9,
            sequence: 1,
            opus: opus_packet(),
        })
        .await
        .expect("host voice");
    let first_voice = first
        .voice_events
        .recv_timeout(TEST_TIMEOUT)
        .expect("same-room host voice");
    assert_eq!(first_voice.stream_id, 9);
    assert_eq!(first_voice.sequence, 1);
    assert!(
        second
            .voice_events
            .recv_timeout(Duration::from_millis(250))
            .is_err(),
        "other room received host audio"
    );

    first
        .commands
        .send(NetworkCommand::SendVoice {
            conversation: room_one.clone(),
            stream_id: 9,
            sequence: 2,
            opus: opus_packet(),
        })
        .await
        .expect("first voice");
    let host_voice = host
        .voice_events
        .recv_timeout(TEST_TIMEOUT)
        .expect("same-room client voice");
    assert_eq!(host_voice.stream_id, 9);
    assert_eq!(host_voice.sequence, 2);
    assert!(
        second
            .voice_events
            .recv_timeout(Duration::from_millis(250))
            .is_err(),
        "other room received forwarded audio"
    );

    host.commands
        .send(NetworkCommand::SetDeafened(true))
        .await
        .expect("host deafen");
    first
        .commands
        .send(NetworkCommand::SendVoice {
            conversation: room_one.clone(),
            stream_id: 9,
            sequence: 3,
            opus: opus_packet(),
        })
        .await
        .expect("deafened host forward");
    assert!(
        host.voice_events
            .recv_timeout(Duration::from_millis(250))
            .is_err(),
        "deafened host played audio"
    );
    assert!(
        second
            .voice_events
            .recv_timeout(Duration::from_millis(250))
            .is_err(),
        "deafened host forwarded audio to other room"
    );

    second
        .commands
        .send(NetworkCommand::JoinVoice {
            conversation: room_one.clone(),
        })
        .await
        .expect("second room one");
    tokio::time::sleep(Duration::from_millis(150)).await;
    first
        .commands
        .send(NetworkCommand::SendVoice {
            conversation: room_two.clone(),
            stream_id: 9,
            sequence: 99,
            opus: opus_packet(),
        })
        .await
        .expect("stale capture frame from the previous room");
    first
        .commands
        .send(NetworkCommand::SendVoice {
            conversation: room_one.clone(),
            stream_id: 9,
            sequence: 4,
            opus: opus_packet(),
        })
        .await
        .expect("relayed client voice");
    let relayed = second
        .voice_events
        .recv_timeout(TEST_TIMEOUT)
        .expect("same-room forwarded client voice");
    assert_eq!(relayed.stream_id, 9);
    assert_eq!(relayed.sequence, 4);
    assert!(
        host.voice_events
            .recv_timeout(Duration::from_millis(250))
            .is_err(),
        "deafened host played relayed audio"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relayed_community_chat_keeps_the_authenticated_member_attribution() {
    let mut host = spawn("host");
    let mut first = spawn("first");
    let mut second = spawn("second");
    let (_, community_invite) = listening(&mut host).await;
    let invite = community_invite.expect("community invite");
    let initial = community_snapshot(&mut host).await;
    let text_channel = initial
        .channels
        .iter()
        .find(|channel| channel.kind == ChannelKind::Text)
        .expect("default text channel")
        .id
        .clone();

    first
        .commands
        .send(NetworkCommand::Join {
            invite: invite.clone(),
            nickname: "first".into(),
        })
        .await
        .expect("first join");
    let _ = connected(&mut first).await;
    let first_peer = connected(&mut host).await;

    second
        .commands
        .send(NetworkCommand::Join {
            invite,
            nickname: "second".into(),
        })
        .await
        .expect("second join");
    let _ = connected(&mut second).await;
    let _ = connected(&mut host).await;

    let snapshot = loop {
        if let NetworkEvent::CommunityUpdated(snapshot) = event(&mut second).await
            && snapshot
                .members
                .iter()
                .any(|member| member.id == first_peer)
        {
            break snapshot;
        }
    };
    let conversation = ConversationId::Channel {
        community: snapshot.id,
        channel: text_channel,
    };
    first
        .commands
        .send(NetworkCommand::SendMessage {
            message_id: MessageId::new(),
            conversation,
            text: "from the first member".into(),
        })
        .await
        .expect("member chat");

    loop {
        if let NetworkEvent::MessageReceived(message) = event(&mut second).await {
            assert_eq!(message.sender, first_peer);
            assert_eq!(message.sender_name, "first");
            assert_eq!(message.text, "from the first member");
            break;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unexpected_direct_peer_disconnect_leaves_local_voice() {
    let mut host = spawn("host");
    let mut client = spawn("client");
    let (friend_invite, _) = listening(&mut host).await;
    client
        .commands
        .send(NetworkCommand::ConnectFriend {
            invite: friend_invite,
            nickname: "client".into(),
        })
        .await
        .expect("friend join");
    let host_peer = connected(&mut client).await;
    let client_peer = connected(&mut host).await;
    client
        .commands
        .send(NetworkCommand::JoinVoice {
            conversation: ConversationId::Direct(host_peer),
        })
        .await
        .expect("client voice join");
    host.commands
        .send(NetworkCommand::JoinVoice {
            conversation: ConversationId::Direct(client_peer),
        })
        .await
        .expect("host voice join");
    host.commands
        .send(NetworkCommand::Shutdown)
        .await
        .expect("host shutdown");

    local_voice_left(&mut client).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unexpected_community_host_disconnect_leaves_local_voice() {
    let mut host = spawn("host");
    let mut client = spawn("client");
    let (_, community_invite) = listening(&mut host).await;
    client
        .commands
        .send(NetworkCommand::Join {
            invite: community_invite.expect("community invite"),
            nickname: "client".into(),
        })
        .await
        .expect("community join");
    let snapshot = community_snapshot(&mut client).await;
    let _ = connected(&mut client).await;
    let _ = connected(&mut host).await;
    let voice_channel = snapshot
        .channels
        .iter()
        .find(|channel| channel.kind == ChannelKind::Voice)
        .expect("default voice channel")
        .id
        .clone();
    client
        .commands
        .send(NetworkCommand::JoinVoice {
            conversation: ConversationId::Channel {
                community: snapshot.id,
                channel: voice_channel,
            },
        })
        .await
        .expect("client voice join");
    host.commands
        .send(NetworkCommand::Shutdown)
        .await
        .expect("host shutdown");

    local_voice_left(&mut client).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn disconnect_closes_listener_and_rejects_new_admissions() {
    let mut host = spawn("host");
    let mut client = spawn("client");
    let (friend_invite, _) = listening(&mut host).await;

    host.commands
        .send(NetworkCommand::Disconnect)
        .await
        .expect("host disconnect");
    offline(&mut host).await;

    client
        .commands
        .send(NetworkCommand::ConnectFriend {
            invite: friend_invite,
            nickname: "client".into(),
        })
        .await
        .expect("new admission attempt");
    loop {
        if matches!(
            event(&mut client).await,
            NetworkEvent::Disconnected { peer: None, .. }
        ) {
            break;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn member_disconnect_broadcasts_voice_departure_to_remaining_room_members() {
    let mut host = spawn("host");
    let mut departing = spawn("departing");
    let mut remaining = spawn("remaining");
    let (_, community_invite) = listening(&mut host).await;
    let invite = community_invite.expect("community invite");
    let snapshot = community_snapshot(&mut host).await;
    let room = ConversationId::Channel {
        community: snapshot.id,
        channel: snapshot
            .channels
            .iter()
            .find(|channel| channel.kind == ChannelKind::Voice)
            .expect("default voice channel")
            .id
            .clone(),
    };

    departing
        .commands
        .send(NetworkCommand::Join {
            invite: invite.clone(),
            nickname: "departing".into(),
        })
        .await
        .expect("departing join");
    let _ = connected(&mut departing).await;
    let departing_peer = connected(&mut host).await;
    remaining
        .commands
        .send(NetworkCommand::Join {
            invite,
            nickname: "remaining".into(),
        })
        .await
        .expect("remaining join");
    let _ = connected(&mut remaining).await;
    let _ = connected(&mut host).await;

    departing
        .commands
        .send(NetworkCommand::JoinVoice {
            conversation: room.clone(),
        })
        .await
        .expect("departing voice join");
    remaining
        .commands
        .send(NetworkCommand::JoinVoice {
            conversation: room.clone(),
        })
        .await
        .expect("remaining voice join");

    // Let both bounded control writers deliver their joins before asking one
    // member to leave. The assertion below consumes any queued intermediate
    // state and requires the post-departure state from the host.
    tokio::time::sleep(Duration::from_millis(200)).await;

    departing
        .commands
        .send(NetworkCommand::Disconnect)
        .await
        .expect("member disconnect");
    offline(&mut departing).await;

    loop {
        if let NetworkEvent::VoiceStateChanged {
            conversation: Some(conversation),
            participants,
        } = event(&mut remaining).await
            && conversation == room
            && participants.len() == 1
            && participants
                .iter()
                .all(|participant| participant.peer != departing_peer)
        {
            break;
        }
    }
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn inbound_approved_friend_persists_and_reconnects_without_an_invite_token() {
    let host_identity = Identity::generate().expect("host identity");
    let client_identity = Identity::generate().expect("client identity");
    let mut host = Network::spawn(
        host_identity.clone(),
        NetworkConfig {
            bind: loopback(),
            nickname: "host".into(),
            ..NetworkConfig::default()
        },
    )
    .expect("host network");
    let mut client = Network::spawn(
        client_identity.clone(),
        NetworkConfig {
            bind: loopback(),
            nickname: "client".into(),
            ..NetworkConfig::default()
        },
    )
    .expect("client network");
    let (friend_invite, _) = listening(&mut host).await;
    client
        .commands
        .send(NetworkCommand::ConnectFriend {
            invite: friend_invite,
            nickname: "client".into(),
        })
        .await
        .expect("initial friend join");
    let host_peer = connected(&mut client).await;
    let approved = loop {
        if let NetworkEvent::FriendApproved(friend) = event(&mut host).await {
            break friend;
        }
    };
    assert_eq!(approved.peer, *client_identity.peer_id());
    assert_eq!(
        approved.certificate_sha256,
        client_identity.certificate_sha256()
    );
    assert_eq!(approved.endpoint, client.local_addr.to_string());

    let directory = tempfile::tempdir().expect("temporary profile directory");
    let path = directory.path().join("profile.bin");
    let storage = Storage::open(&path).expect("open profile storage");
    storage
        .save_profile(LocalProfile {
            approved_friends: vec![approved.clone()],
            ..LocalProfile::default()
        })
        .expect("persist approved friend");
    drop(storage);
    let reloaded = Storage::open(&path).expect("reload profile storage");
    assert_eq!(reloaded.profile().approved_friends, vec![approved.clone()]);

    host.commands
        .send(NetworkCommand::Shutdown)
        .await
        .expect("original host shutdown");
    loop {
        if matches!(event(&mut client).await, NetworkEvent::Disconnected { .. }) {
            break;
        }
    }
    drop(host);

    let mut restarted = Network::spawn(
        host_identity,
        NetworkConfig {
            bind: loopback(),
            nickname: "host restart".into(),
            approved_friends: reloaded
                .profile()
                .approved_friends
                .iter()
                .map(|friend| friend.peer.clone())
                .collect(),
            ..NetworkConfig::default()
        },
    )
    .expect("restarted host network");
    restarted
        .commands
        .send(NetworkCommand::ReconnectFriend {
            friend: approved,
            nickname: "host restart".into(),
        })
        .await
        .expect("tokenless reconnect command");
    assert_eq!(connected(&mut restarted).await, *client_identity.peer_id());
    assert_eq!(connected(&mut client).await, host_peer);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kicked_identity_cannot_rejoin_with_a_still_valid_community_invite() {
    let mut host = spawn("host");
    let mut client = spawn("client");
    let (_, community_invite) = listening(&mut host).await;
    let invite = community_invite.expect("community invite");
    client
        .commands
        .send(NetworkCommand::Join {
            invite: invite.clone(),
            nickname: "client".into(),
        })
        .await
        .expect("initial join");
    let _ = connected(&mut client).await;
    let client_peer = connected(&mut host).await;
    host.commands
        .send(NetworkCommand::Kick { peer: client_peer })
        .await
        .expect("kick");
    loop {
        if matches!(event(&mut client).await, NetworkEvent::Disconnected { .. }) {
            break;
        }
    }
    client
        .commands
        .send(NetworkCommand::Join {
            invite,
            nickname: "client".into(),
        })
        .await
        .expect("rejoin command");
    loop {
        if matches!(event(&mut client).await, NetworkEvent::Disconnected { .. }) {
            break;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bad_pin_wrong_purpose_malformed_and_revoked_invites_are_rejected() {
    let mut host = spawn("host");
    let mut client = spawn("client");
    let (friend_invite, community_invite) = listening(&mut host).await;
    let community_invite = community_invite.expect("community invite");

    client
        .commands
        .send(NetworkCommand::ConnectFriend {
            invite: community_invite,
            nickname: "client".into(),
        })
        .await
        .expect("wrong purpose command");
    loop {
        if let NetworkEvent::Error(reason) = event(&mut client).await {
            assert!(reason.contains("purpose"));
            break;
        }
    }
    client
        .commands
        .send(NetworkCommand::ConnectFriend {
            invite: "not-an-invite".into(),
            nickname: "client".into(),
        })
        .await
        .expect("malformed command");
    loop {
        if let NetworkEvent::Error(reason) = event(&mut client).await {
            assert!(reason.contains("invalid invite"));
            break;
        }
    }

    let mut wrong_pin = Invite::decode(&friend_invite).expect("decode invite");
    wrong_pin.certificate_sha256 = "00".repeat(32);
    client
        .commands
        .send(NetworkCommand::ConnectFriend {
            invite: wrong_pin.encode().expect("encode bad pin"),
            nickname: "client".into(),
        })
        .await
        .expect("bad pin command");
    loop {
        if let NetworkEvent::Disconnected { reason, .. } = event(&mut client).await {
            assert!(reason.contains("fingerprint") || reason.contains("certificate"));
            break;
        }
    }

    host.commands
        .send(NetworkCommand::RevokeInvites)
        .await
        .expect("revoke command");
    loop {
        if let NetworkEvent::Listening {
            friend_invite,
            community_invite,
            ..
        } = event(&mut host).await
        {
            assert!(
                friend_invite.is_empty(),
                "revocation clears the friend invite"
            );
            assert!(
                community_invite.is_none(),
                "revocation clears the community invite"
            );
            break;
        }
    }
    client
        .commands
        .send(NetworkCommand::ConnectFriend {
            invite: friend_invite,
            nickname: "client".into(),
        })
        .await
        .expect("revoked command");
    loop {
        if matches!(event(&mut client).await, NetworkEvent::Disconnected { .. }) {
            break;
        }
    }
}
