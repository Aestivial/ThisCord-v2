use anyhow::{Context, Result, bail};
use crossterm::{
    event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    execute, terminal,
};
use ratatui::{
    Frame, Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Layout},
    style::{Color, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph, Wrap},
};
use std::{
    collections::BTreeMap,
    io::{IsTerminal, stdout},
    net::{Ipv4Addr, SocketAddr, UdpSocket},
    path::PathBuf,
    time::Duration,
};
use thiscord::{
    ChannelKind, CommunityId, CommunitySnapshot, ConversationId, Invite, InvitePurpose,
    NetworkCommand, NetworkEvent, PeerId, PeerSummary, VoiceParticipant,
    app_runtime::{AppRuntime, RuntimeEvent, UserSettings, listener_address},
    parse_reachable_endpoint,
};

const AMBER: Color = Color::Rgb(255, 190, 122);
const MINT: Color = Color::Rgb(113, 224, 205);
const KEY_HELP: &str = "Esc Back   Ctrl+C Quit";
const INVITE_LIMIT: usize = 4096;

#[derive(Clone, Copy, Debug)]
enum Hosting {
    Direct,
    Group,
    Configure,
}

#[derive(Clone, Copy)]
enum Field {
    Name,
    Address(Hosting),
    RoomName,
    Invite,
}

impl Field {
    fn limit(self) -> usize {
        match self {
            Self::Name | Self::RoomName => 64,
            Self::Address(_) => 96,
            Self::Invite => INVITE_LIMIT,
        }
    }
}

#[derive(Clone)]
enum Waiting {
    Setup(Hosting),
    CreateRoom,
    Admit(InvitePurpose, PeerId),
    Reconnect(PeerId),
    Voice(ConversationId, bool),
}

enum View {
    Home,
    Input(Field, String),
    Waiting(Waiting),
    FriendInvite,
    Friends,
    Call,
}

struct Console {
    runtime: AppRuntime,
    settings: UserSettings,
    me: Option<PeerId>,
    friends: BTreeMap<PeerId, PeerSummary>,
    rooms: BTreeMap<CommunityId, CommunitySnapshot>,
    view: View,
    status: String,
    configured: String,
    listening: Option<String>,
    port: u16,
    direct_invite: String,
    group_invite: Option<String>,
    call: Option<ConversationId>,
    can_invite_to_call: bool,
    participants: Vec<VoiceParticipant>,
    muted: bool,
    deafened: bool,
    mic: Option<bool>,
    selection: usize,
}

impl Console {
    fn new(runtime: AppRuntime) -> Self {
        let data = runtime.initial_state();
        Self {
            runtime,
            settings: data.settings.unwrap_or_default(),
            me: data.peer_id,
            friends: data
                .contacts
                .into_iter()
                .map(|mut p| {
                    p.online = false;
                    (p.id.clone(), p)
                })
                .collect(),
            rooms: data
                .communities
                .into_iter()
                .map(|r| (r.id.clone(), r))
                .collect(),
            view: if data.nickname.is_some() {
                View::Home
            } else {
                View::Input(Field::Name, String::new())
            },
            status: String::new(),
            configured: data.advertise,
            listening: None,
            port: data.bind_port,
            direct_invite: String::new(),
            group_invite: None,
            call: None,
            can_invite_to_call: false,
            participants: Vec::new(),
            muted: true,
            deafened: false,
            mic: None,
            selection: 0,
        }
    }

    fn set_wait(&mut self, waiting: Waiting, result: Result<(), String>) {
        match result {
            Ok(()) => {
                self.view = View::Waiting(waiting);
                self.status.clear();
            }
            Err(error) => self.status = error,
        }
    }

    fn begin_host(&mut self, kind: Hosting) {
        if self.listening.is_some() {
            self.host_ready(kind);
        } else {
            self.view = View::Input(Field::Address(kind), self.configured.clone());
        }
    }

    fn host_ready(&mut self, kind: Hosting) {
        match kind {
            Hosting::Direct => self.view = View::FriendInvite,
            Hosting::Configure => {
                self.view = View::Home;
                self.status = "Host address saved.".into();
            }
            Hosting::Group => {
                if let Some(room) = self
                    .rooms
                    .values()
                    .find(|r| Some(&r.owner) == self.me.as_ref())
                {
                    self.enter_room(room.clone(), true);
                } else {
                    self.view = View::Input(Field::RoomName, "Game night".into());
                }
            }
        }
        if matches!(self.view, View::FriendInvite) && self.direct_invite.is_empty() {
            self.refresh_invites();
        }
    }

    fn enter_room(&mut self, room: CommunitySnapshot, hosted: bool) {
        let voice = room.channels.iter().find(|c| c.kind == ChannelKind::Voice);
        let conversation = voice.map(|channel| ConversationId::Channel {
            community: room.id.clone(),
            channel: channel.id.clone(),
        });
        self.rooms.insert(room.id.clone(), room);
        if let Some(conversation) = conversation {
            self.enter_voice(conversation, hosted);
        } else {
            self.view = View::Home;
            self.status = "This room has no voice channel. Ask the host to add one.".into();
        }
    }

    fn enter_voice(&mut self, conversation: ConversationId, hosted: bool) {
        let result = self.runtime.send(NetworkCommand::JoinVoice {
            conversation: conversation.clone(),
        });
        self.set_wait(Waiting::Voice(conversation, hosted), result);
    }

    fn refresh_invites(&mut self) {
        self.status = match self.runtime.send(NetworkCommand::RefreshInvites) {
            Ok(()) => "Refreshing invites…".into(),
            Err(error) => error,
        };
    }

    fn copy_invite(&mut self, group: bool) {
        let invite = if group {
            self.group_invite.as_deref().unwrap_or_default()
        } else {
            &self.direct_invite
        };
        if invite.is_empty() {
            self.status = "No invite yet. Press R to refresh.".into();
            return;
        }
        self.status = match arboard::Clipboard::new().and_then(|mut clip| clip.set_text(invite)) {
            Ok(()) => "Invite copied. Send it privately to your friends.".into(),
            Err(_) => "Clipboard unavailable. Try copying again.".into(),
        };
    }

    fn submit(&mut self, field: Field, value: &str) {
        let value = value.trim();
        match field {
            Field::Name => {
                if value.is_empty() || value.chars().count() > 48 {
                    self.status = "Enter a display name of 1–48 characters.".into();
                } else {
                    self.status = match self.runtime.create_profile(value.to_owned()) {
                        Ok(()) => "Setting up your profile…".into(),
                        Err(error) => error,
                    };
                }
            }
            Field::Address(kind) => match parse_reachable_endpoint(value) {
                Ok(address) => {
                    let result = self
                        .runtime
                        .save_connection(address.to_string(), self.port.to_string());
                    self.set_wait(Waiting::Setup(kind), result);
                }
                Err(_) => {
                    self.status = "Enter an IP and port, for example 192.168.1.10:7462.".into()
                }
            },
            Field::RoomName => {
                let Some(advertise) = self.listening.clone() else {
                    self.begin_host(Hosting::Group);
                    return;
                };
                if value.is_empty() {
                    self.status = "Enter a room name.".into();
                    return;
                }
                let result = self.runtime.send(NetworkCommand::Host {
                    bind: listener_address(self.port),
                    advertise,
                    name: value.to_owned(),
                });
                self.set_wait(Waiting::CreateRoom, result);
            }
            Field::Invite => {
                let Ok(invite) = Invite::decode(value) else {
                    self.status =
                        "That invite is incomplete or invalid. Paste the full invite.".into();
                    return;
                };
                let nickname = self.settings.nickname.clone();
                let command = match &invite.purpose {
                    InvitePurpose::Friend => NetworkCommand::ConnectFriend {
                        invite: value.into(),
                        nickname,
                    },
                    InvitePurpose::Community { .. } => NetworkCommand::Join {
                        invite: value.into(),
                        nickname,
                    },
                };
                let result = self.runtime.send(command);
                self.set_wait(
                    Waiting::Admit(
                        invite.purpose,
                        PeerId(invite.certificate_sha256.to_lowercase()),
                    ),
                    result,
                );
            }
        }
    }

    fn update(&mut self, event: RuntimeEvent) {
        let pending = match &self.view {
            View::Waiting(waiting) => Some(waiting.clone()),
            _ => None,
        };
        match event {
            RuntimeEvent::ProfileReady {
                peer_id, settings, ..
            } => {
                self.me = Some(peer_id);
                self.settings = settings;
                self.view = View::Home;
                self.status.clear();
            }
            RuntimeEvent::AudioReady(audio) => {
                self.mic = Some(audio.capture_available);
                self.muted = true;
                self.deafened = false;
                if !audio.capture_available {
                    self.status =
                        "Listen only. Set a default microphone in Windows and rejoin to talk."
                            .into();
                }
            }
            RuntimeEvent::AudioUnavailable(reason) => {
                self.mic = Some(false);
                self.status = reason;
            }
            RuntimeEvent::Network(event) => match event {
                NetworkEvent::Listening {
                    endpoint,
                    friend_invite,
                    community_invite,
                } => {
                    self.configured = endpoint.clone();
                    self.listening = Some(endpoint);
                    self.direct_invite = friend_invite;
                    self.group_invite = community_invite;
                    if self.status == "Refreshing invites…" {
                        self.status = "Fresh invite ready. Press C to copy.".into();
                    }
                    if let Some(Waiting::Setup(kind)) = pending {
                        self.host_ready(kind);
                    }
                }
                NetworkEvent::FriendUpdated(friend) => {
                    self.friends.insert(friend.id.clone(), friend);
                }
                NetworkEvent::Connected { peer } => {
                    let expected = match &pending {
                        Some(
                            Waiting::Admit(InvitePurpose::Friend, id) | Waiting::Reconnect(id),
                        ) => id == &peer.id,
                        _ => {
                            matches!(self.view, View::FriendInvite)
                                && self.friends.contains_key(&peer.id)
                        }
                    };
                    if expected {
                        self.enter_voice(ConversationId::Direct(peer.id), false);
                    }
                }
                NetworkEvent::CommunityUpdated(room) => {
                    if matches!(pending, Some(Waiting::Admit(InvitePurpose::Community { community_id }, _)) if community_id == room.id)
                    {
                        self.enter_room(room, false);
                    } else {
                        self.rooms.insert(room.id.clone(), room);
                    }
                }
                NetworkEvent::HostedCommunityUpdated(room)
                    if matches!(pending, Some(Waiting::CreateRoom)) =>
                {
                    if let Some(owner) = self.me.clone() {
                        self.enter_room(
                            CommunitySnapshot {
                                id: room.id,
                                name: room.name,
                                owner,
                                channels: room.channels,
                                members: Vec::new(),
                            },
                            true,
                        );
                    }
                }
                NetworkEvent::VoiceStateChanged {
                    conversation,
                    participants,
                } => {
                    if let Some(active) = conversation {
                        if let Some(Waiting::Voice(expected, hosted)) = pending
                            && expected == active
                        {
                            self.call = Some(active.clone());
                            self.can_invite_to_call = hosted;
                            self.view = View::Call;
                        }
                        if self.call.as_ref() == Some(&active) {
                            self.participants = participants;
                        }
                    } else if self.call.take().is_some() {
                        self.participants.clear();
                        self.mic = None;
                        self.can_invite_to_call = false;
                        self.view = View::Home;
                        self.status = "Call ended.".into();
                    }
                }
                NetworkEvent::Offline { reason } => {
                    self.listening = None;
                    self.direct_invite.clear();
                    self.group_invite = None;
                    self.call = None;
                    self.view = View::Home;
                    self.status = reason;
                }
                NetworkEvent::Disconnected { reason, .. } | NetworkEvent::Error(reason) => {
                    self.error(reason);
                }
                _ => {}
            },
            RuntimeEvent::Error(reason) => self.error(reason),
        }
    }

    fn error(&mut self, reason: String) {
        self.status = reason;
        if matches!(&self.view, View::Waiting(_)) {
            self.view = View::Home;
        }
    }

    fn append_input(&mut self, text: &str) {
        if let View::Input(field, input) = &mut self.view {
            for character in text.chars().filter(|c| !c.is_control()) {
                if input.len() + character.len_utf8() > field.limit() {
                    break;
                }
                input.push(character);
            }
        }
    }

    fn key(&mut self, key: KeyEvent) -> bool {
        if key.kind == KeyEventKind::Release {
            return false;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            return true;
        }
        if let View::Input(field, input) = &self.view {
            let field = *field;
            match key.code {
                KeyCode::Enter => self.submit(field, &input.clone()),
                KeyCode::Esc if matches!(field, Field::Name) => return true,
                KeyCode::Esc => self.view = View::Home,
                KeyCode::F(2) if matches!(field, Field::Address(_)) => {
                    match lan_address(self.port) {
                        Ok(address) => self.view = View::Input(field, address.to_string()),
                        Err(_) => {
                            self.status =
                                "Could not detect a LAN address. Enter it manually.".into()
                        }
                    }
                }
                KeyCode::Char('v') if ctrl => {
                    match arboard::Clipboard::new().and_then(|mut clip| clip.get_text()) {
                        Ok(text) => self.append_input(&text),
                        Err(_) => self.status = "Nothing to paste from the clipboard.".into(),
                    }
                }
                KeyCode::Char('u') if ctrl => self.view = View::Input(field, String::new()),
                KeyCode::Backspace => {
                    if let View::Input(_, value) = &mut self.view {
                        value.pop();
                    }
                }
                KeyCode::Char(c) if !ctrl => self.append_input(c.encode_utf8(&mut [0; 4])),
                _ => {}
            }
            return false;
        }
        let KeyEventKind::Press = key.kind else {
            return false;
        };
        match (&self.view, key.code) {
            (View::Home, KeyCode::Char('1')) => self.begin_host(Hosting::Direct),
            (View::Home, KeyCode::Char('2')) => self.begin_host(Hosting::Group),
            (View::Home, KeyCode::Char('3')) => {
                self.view = View::Input(Field::Invite, String::new())
            }
            (View::Home, KeyCode::Char('4')) => {
                self.selection = 0;
                self.view = View::Friends;
            }
            (View::Home, KeyCode::Char('5')) => {
                self.view =
                    View::Input(Field::Address(Hosting::Configure), self.configured.clone());
            }
            (View::Home, KeyCode::Char('q') | KeyCode::Esc) => return true,
            (View::FriendInvite, KeyCode::Char('c')) => self.copy_invite(false),
            (View::FriendInvite, KeyCode::Char('r')) => self.refresh_invites(),
            (View::Friends, KeyCode::Up) => self.selection = self.selection.saturating_sub(1),
            (View::Friends, KeyCode::Down) => {
                self.selection = (self.selection + 1).min(self.friends.len().saturating_sub(1))
            }
            (View::Friends, KeyCode::Enter) => {
                if let Some(friend) = self.friends.values().nth(self.selection).cloned() {
                    if friend.online {
                        self.enter_voice(ConversationId::Direct(friend.id), false);
                    } else {
                        let result = self.runtime.reconnect_friend(friend.id.clone());
                        self.set_wait(Waiting::Reconnect(friend.id), result);
                    }
                }
            }
            (View::Call, KeyCode::Char('m')) if self.mic == Some(true) => {
                match self.runtime.set_muted(!self.muted) {
                    Ok(()) => self.muted = !self.muted,
                    Err(error) => self.status = error,
                }
            }
            (View::Call, KeyCode::Char('d')) => match self.runtime.set_deafened(!self.deafened) {
                Ok(()) => self.deafened = !self.deafened,
                Err(error) => self.status = error,
            },
            (View::Call, KeyCode::Char('o')) => {
                let mut settings = self.settings.clone();
                settings.open_mic = !settings.open_mic;
                match self.runtime.update_settings(settings.clone()) {
                    Ok(()) => self.settings = settings,
                    Err(error) => self.status = error,
                }
            }
            (View::Call, KeyCode::Char('c')) if self.can_invite_to_call => self.copy_invite(true),
            (View::Call, KeyCode::Char('r')) if self.can_invite_to_call => self.refresh_invites(),
            (View::Call, KeyCode::Esc | KeyCode::Char('q')) => {
                if let Err(error) = self.runtime.send(NetworkCommand::LeaveVoice) {
                    self.status = error;
                }
            }
            (View::Waiting(Waiting::Voice(..)), KeyCode::Esc) => {
                match self.runtime.send(NetworkCommand::LeaveVoice) {
                    Ok(()) => self.view = View::Home,
                    Err(error) => self.status = error,
                }
            }
            (_, KeyCode::Esc) => {
                self.view = View::Home;
                self.status.clear();
            }
            _ => {}
        }
        false
    }

    fn name(&self, peer: &PeerId) -> &str {
        if Some(peer) == self.me.as_ref() {
            return &self.settings.nickname;
        }
        self.friends
            .get(peer)
            .or_else(|| {
                self.rooms
                    .values()
                    .flat_map(|r| &r.members)
                    .find(|p| &p.id == peer)
            })
            .map_or("Guest", |p| p.name.as_str())
    }

    fn draw(&self, frame: &mut Frame) {
        if frame.area().width < 50 || frame.area().height < 14 {
            frame.render_widget(
                Paragraph::new("Enlarge this terminal to 50 columns by 14 rows.")
                    .wrap(Wrap { trim: true }),
                frame.area(),
            );
            return;
        }
        let [header, content, status] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Min(4),
            Constraint::Length(2),
        ])
        .areas(frame.area());
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(" THISCORD ", Style::default().fg(Color::Black).bg(AMBER)),
                Span::raw(format!(
                    "  Voice terminal  {}",
                    safe(&self.settings.nickname)
                )),
            ])),
            header,
        );
        let (title, lines) = self.content(content.height.saturating_sub(2).into());
        let block = Block::default()
            .title(format!(" {title} "))
            .borders(Borders::ALL)
            .border_style(Style::default().fg(AMBER));
        frame.render_widget(
            Paragraph::new(lines)
                .block(block)
                .wrap(Wrap { trim: false }),
            content,
        );
        frame.render_widget(
            Paragraph::new(safe(&self.status))
                .style(Style::default().fg(MINT))
                .wrap(Wrap { trim: true }),
            status,
        );
    }

    fn content(&self, height: usize) -> (&'static str, Vec<Line<'static>>) {
        let lines = |items: &[&'static str]| items.iter().copied().map(Line::from).collect();
        match &self.view {
            View::Home => (
                "Start a call",
                lines(&[
                    "",
                    "  1   Invite a friend     One-to-one voice",
                    "  2   Host a group        Up to eight people",
                    "  3   Join an invite      Paste a ThisCord v2 invite",
                    "  4   Saved friends       Call or reconnect",
                    "  5   Host address        Change LAN or internet address",
                    "",
                    "  Q   Quit",
                ]),
            ),
            View::Input(field, input) => {
                let (title, hint) = match field {
                    Field::Name => ("Your name", "Give friends a name to recognize you by."),
                    Field::Address(_) => (
                        "Host address",
                        "F2 detects your LAN address. For the internet, enter a reachable public IP:port.",
                    ),
                    Field::RoomName => (
                        "Group name",
                        "Pick a name for the room. Enter accepts Game night.",
                    ),
                    Field::Invite => (
                        "Join",
                        "Paste an invite from ThisCord v2. Ctrl+V also works.",
                    ),
                };
                let shown = if matches!(field, Field::Invite) && !input.is_empty() {
                    format!("Invite entered ({} characters)", input.chars().count())
                } else {
                    safe(input)
                };
                (
                    title,
                    vec![
                        Line::from(""),
                        Line::from(format!("  {hint}")),
                        Line::from(""),
                        Line::styled(format!("  > {shown}▏"), Style::default().fg(MINT)),
                        Line::from(""),
                        Line::from(format!("  Enter Continue   Ctrl+U Clear   {KEY_HELP}")),
                    ],
                )
            }
            View::Waiting(_) => (
                "Connecting",
                lines(&["", "  Working…", "", "  Esc Back   Ctrl+C Quit"]),
            ),
            View::FriendInvite => (
                "Invite a friend",
                lines(&[
                    "",
                    "  C   Copy invite",
                    "  R   Refresh invites",
                    "",
                    "  Share it privately. Your call opens when your friend joins.",
                    "",
                    "  Esc Back   Ctrl+C Quit",
                ]),
            ),
            View::Friends => {
                let visible = height.saturating_sub(5).max(1);
                let offset = self.selection.saturating_sub(visible - 1);
                let mut out = lines(&[
                    "",
                    "  Up/Down Select   Enter Call or reconnect   Esc Back",
                    "",
                ]);
                if self.friends.is_empty() {
                    out.push(Line::from(
                        "  No saved friends. Join or send an invite first.",
                    ));
                }
                for (index, person) in self.friends.values().enumerate().skip(offset).take(visible)
                {
                    let prefix = if index == self.selection {
                        "  >"
                    } else {
                        "   "
                    };
                    let online = if person.online { "online" } else { "offline" };
                    out.push(Line::from(format!(
                        "{prefix} {} ({online})",
                        safe(&person.name)
                    )));
                }
                ("Saved friends", out)
            }
            View::Call => {
                let label = match &self.call {
                    Some(ConversationId::Direct(peer)) => {
                        format!("Direct call with {}", safe(self.name(peer)))
                    }
                    Some(ConversationId::Channel { community, .. }) => format!(
                        "Group call · {}",
                        self.rooms
                            .get(community)
                            .map_or_else(|| "Voice room".into(), |r| safe(&r.name))
                    ),
                    None => "Voice call".into(),
                };
                let input = match self.mic {
                    None => "Opening audio",
                    Some(false) => "Listen only",
                    Some(true) if self.muted => "Mic muted",
                    Some(true) if self.settings.open_mic => "Voice activation",
                    Some(true) => "Hold Right Ctrl to talk",
                };
                let output = if self.deafened {
                    "Deafened"
                } else {
                    "Audio on"
                };
                let mut out = vec![
                    Line::from(format!("  {label}")),
                    Line::from(format!("  {input}  ·  {output}")),
                    Line::from(""),
                ];
                out.extend(lines(&[
                    "  M Mute/Unmute   D Deafen   O Voice activation   Esc Leave",
                ]));
                if self.can_invite_to_call {
                    out.extend(lines(&["  C Copy room invite   R Refresh invites"]));
                }
                out.push(Line::from(""));
                for person in self
                    .participants
                    .iter()
                    .take(height.saturating_sub(out.len()))
                {
                    let state = if person.deafened {
                        "deafened"
                    } else if person.muted {
                        "muted"
                    } else {
                        "mic enabled"
                    };
                    out.push(Line::from(format!(
                        "  {}  ·  {state}",
                        safe(self.name(&person.peer))
                    )));
                }
                ("In voice", out)
            }
        }
    }
}

fn safe(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).take(240).collect()
}

fn lan_address(port: u16) -> std::io::Result<SocketAddr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    // Ask the OS about its default route. UDP connect does not send a packet.
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9))?;
    Ok(SocketAddr::new(socket.local_addr()?.ip(), port))
}

fn run() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let mut data_path = None;
    let mut port = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => {
                println!(
                    "ThisCord voice terminal\nUsage: thiscord-tui [--data-dir PATH] [--bind-port PORT]\nOpen the app to host or join P2P voice. Default UDP port: 7462."
                );
                return Ok(());
            }
            Some("-V" | "--version") => {
                println!("ThisCord TUI {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            Some("--data-dir") => {
                data_path = Some(PathBuf::from(
                    args.next()
                        .filter(|p| !p.is_empty())
                        .context("--data-dir needs a path")?,
                ));
            }
            Some("--bind-port") => {
                port = Some(
                    args.next()
                        .and_then(|p| p.to_str()?.parse::<u16>().ok())
                        .filter(|p| *p != 0)
                        .context("--bind-port must be 1–65535")?,
                );
            }
            _ => bail!("Unknown option. Run thiscord-tui --help."),
        }
    }
    if !std::io::stdin().is_terminal() || !stdout().is_terminal() {
        bail!("Run thiscord-tui from an interactive terminal.");
    }
    let data_path = data_path
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join("ThisCord")))
        .context("No Windows data directory. Pass --data-dir PATH.")?;
    let mut app = Console::new(AppRuntime::start_terminal(data_path, port)?);
    let _screen = ScreenGuard::enter()?;
    let mut terminal = Terminal::new(CrosstermBackend::new(stdout()))?;
    let mut dirty = true;
    loop {
        while let Some(event) = app.runtime.try_recv() {
            app.update(event);
            dirty = true;
        }
        if dirty {
            terminal.draw(|frame| app.draw(frame))?;
            dirty = false;
        }
        if event::poll(Duration::from_millis(100))? {
            match event::read()? {
                Event::Key(key) if app.key(key) => break,
                Event::Paste(text) => app.append_input(&text),
                _ => {}
            }
            dirty = true;
        }
    }
    Ok(())
}

struct ScreenGuard;

impl ScreenGuard {
    fn enter() -> Result<Self> {
        terminal::enable_raw_mode()?;
        let guard = Self;
        execute!(
            stdout(),
            terminal::EnterAlternateScreen,
            crossterm::cursor::Hide
        )?;
        Ok(guard)
    }
}

impl Drop for ScreenGuard {
    fn drop(&mut self) {
        let _ = execute!(
            stdout(),
            crossterm::cursor::Show,
            terminal::LeaveAlternateScreen
        );
        let _ = terminal::disable_raw_mode();
    }
}

fn main() -> Result<()> {
    run()
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use std::time::Instant;

    fn console(name: &str) -> (tempfile::TempDir, Console) {
        let dir = tempfile::tempdir().unwrap();
        let port = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let mut app =
            Console::new(AppRuntime::start_terminal(dir.path().into(), Some(port)).unwrap());
        app.submit(Field::Name, name);
        pump([&mut app], |peers| matches!(peers[0].view, View::Home));
        (dir, app)
    }

    fn pump<const N: usize>(
        mut peers: [&mut Console; N],
        done: impl Fn(&[&mut Console; N]) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(12);
        while Instant::now() < deadline {
            for peer in &mut peers {
                while let Some(event) = peer.runtime.try_recv() {
                    peer.update(event);
                }
            }
            if done(&peers) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!(
            "terminal flow stalled: {:?}",
            peers.map(|peer| peer.status.clone())
        );
    }

    #[test]
    fn terminal_friend_invite_opens_voice_on_both_peers() {
        let (_host_dir, mut host) = console("Host");
        let (_guest_dir, mut guest) = console("Friend");
        host.begin_host(Hosting::Direct);
        host.submit(
            Field::Address(Hosting::Direct),
            &format!("127.0.0.1:{}", host.port),
        );
        pump([&mut host], |peers| {
            matches!(peers[0].view, View::FriendInvite) && !peers[0].direct_invite.is_empty()
        });
        guest.submit(Field::Invite, &host.direct_invite);
        pump([&mut host, &mut guest], |peers| {
            peers.iter().all(|p| {
                matches!(p.view, View::Call)
                    && matches!(p.call, Some(ConversationId::Direct(_)))
                    && p.participants.len() == 2
            })
        });
        assert!(host.muted && guest.muted);
    }

    #[test]
    fn terminal_group_invite_opens_voice_for_three_peers() {
        let (_host_dir, mut host) = console("Host");
        let (_first_dir, mut first) = console("First");
        let (_second_dir, mut second) = console("Second");
        host.begin_host(Hosting::Group);
        host.submit(
            Field::Address(Hosting::Group),
            &format!("127.0.0.1:{}", host.port),
        );
        pump([&mut host], |peers| {
            matches!(peers[0].view, View::Input(Field::RoomName, _))
        });
        host.submit(Field::RoomName, "Game night");
        pump([&mut host], |peers| {
            matches!(peers[0].view, View::Call) && peers[0].group_invite.is_some()
        });
        let invite = host.group_invite.as_deref().unwrap();
        first.submit(Field::Invite, invite);
        second.submit(Field::Invite, invite);
        pump([&mut host, &mut first, &mut second], |peers| {
            peers.iter().all(|p| {
                matches!(p.view, View::Call)
                    && matches!(p.call, Some(ConversationId::Channel { .. }))
                    && p.participants.len() == 3
            })
        });
        let mut terminal = Terminal::new(TestBackend::new(80, 18)).unwrap();
        terminal.draw(|frame| host.draw(frame)).unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(screen.contains("Group call · Game night") && screen.contains("Copy room invite"));
        assert!(screen.contains("First") && screen.contains("Second"));
        assert!(!guest_invite_visible(&host, &screen));
    }

    fn guest_invite_visible(host: &Console, screen: &str) -> bool {
        host.group_invite
            .as_deref()
            .is_some_and(|invite| screen.contains(&invite[..24]))
    }
}
