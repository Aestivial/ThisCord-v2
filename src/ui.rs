use crate::app_runtime::{AppRuntime, RuntimeEvent, UserSettings};
use crate::model::{
    ChannelKind, ChatMessage, CommunityId, CommunitySnapshot, ConversationId, Invite,
    InvitePurpose, MessageId, NetworkCommand, NetworkEvent, PeerId, PeerSummary, VoiceParticipant,
};
use eframe::egui::{
    self, Align, Align2, Color32, FontId, Frame, Id, Key, Layout, Margin, RichText, ScrollArea,
    Sense, Stroke, TextEdit, Vec2,
};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::net::SocketAddr;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const RAIL: Color32 = Color32::from_rgb(11, 15, 22);
const SIDEBAR: Color32 = Color32::from_rgb(18, 24, 34);
const CHAT: Color32 = Color32::from_rgb(23, 31, 44);
const ELEVATED: Color32 = Color32::from_rgb(33, 44, 60);
const LINE: Color32 = Color32::from_rgb(55, 68, 87);
const TEXT: Color32 = Color32::from_rgb(246, 242, 232);
const MUTED: Color32 = Color32::from_rgb(185, 197, 214);
const FAINT: Color32 = Color32::from_rgb(151, 166, 186);
const AMBER: Color32 = Color32::from_rgb(255, 190, 122);
const TEAL: Color32 = Color32::from_rgb(113, 224, 205);
const RED: Color32 = Color32::from_rgb(255, 145, 156);
const MAX_RENDERED_MESSAGES: usize = 300;

#[derive(Clone, Debug, PartialEq, Eq)]
enum HomeView {
    Friends,
    Community(CommunityId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FriendsFilter {
    Online,
    All,
}

#[derive(Clone, Debug)]
enum Dialog {
    CreateCommunity { name: String },
    JoinInvite { invite: String },
    Members(CommunityId),
    CreateChannel { name: String, kind: ChannelKind },
    Settings,
    Connection,
    ConfirmKick { peer: PeerId, name: String },
}

#[derive(Clone, Debug)]
struct Toast {
    text: String,
    error: bool,
    until: Instant,
}

#[derive(Clone, Debug)]
enum DeliveryState {
    Sending,
    Delivered,
    AcceptedByHost,
    Failed(String),
}

pub struct ThisCordApp {
    runtime: AppRuntime,
    nickname: String,
    onboarding_name: String,
    setup_complete: bool,
    own_peer: Option<PeerId>,
    view: HomeView,
    friends_filter: FriendsFilter,
    conversation: Option<ConversationId>,
    friends: BTreeMap<PeerId, PeerSummary>,
    communities: BTreeMap<CommunityId, CommunitySnapshot>,
    messages: HashMap<ConversationId, VecDeque<ChatMessage>>,
    delivery: HashMap<MessageId, DeliveryState>,
    composer: String,
    composer_for: Option<ConversationId>,
    drafts: HashMap<ConversationId, String>,
    friend_search: String,
    host_after_setup: bool,
    pending_invite: Option<(InvitePurpose, PeerId)>,
    opening_room: bool,
    dialog: Option<Dialog>,
    settings: UserSettings,
    settings_draft: UserSettings,
    advertise: String,
    bind_port: String,
    friend_invite: String,
    community_invite: Option<String>,
    endpoint: Option<String>,
    status: String,
    connected: bool,
    voice_conversation: Option<ConversationId>,
    voice_participants: Vec<VoiceParticipant>,
    audio_status: Option<String>,
    microphone_available: bool,
    muted: bool,
    deafened: bool,
    toast: Option<Toast>,
    should_scroll: bool,
    exit_at: Option<Instant>,
}

impl ThisCordApp {
    pub fn new(cc: &eframe::CreationContext<'_>, runtime: AppRuntime) -> Self {
        Self::new_with_exit_after(cc, runtime, None)
    }

    pub fn new_with_exit_after(
        cc: &eframe::CreationContext<'_>,
        runtime: AppRuntime,
        exit_after: Option<Duration>,
    ) -> Self {
        configure_style(&cc.egui_ctx);
        let initial = runtime.initial_state();
        let nickname = initial.nickname.unwrap_or_default();
        let settings = initial.settings.unwrap_or_default();
        let friends = initial
            .contacts
            .into_iter()
            .map(|friend| (friend.id.clone(), friend))
            .collect();
        let communities = initial
            .communities
            .into_iter()
            .map(|community| (community.id.clone(), community))
            .collect();
        Self {
            runtime,
            onboarding_name: nickname.clone(),
            setup_complete: !nickname.trim().is_empty(),
            nickname,
            own_peer: initial.peer_id,
            view: HomeView::Friends,
            friends_filter: FriendsFilter::All,
            conversation: None,
            friends,
            communities,
            messages: initial.messages,
            delivery: HashMap::new(),
            composer: String::new(),
            composer_for: None,
            drafts: HashMap::new(),
            friend_search: String::new(),
            host_after_setup: false,
            pending_invite: None,
            opening_room: false,
            dialog: None,
            settings: settings.clone(),
            settings_draft: settings,
            advertise: initial.advertise,
            bind_port: initial.bind_port.to_string(),
            friend_invite: String::new(),
            community_invite: None,
            endpoint: None,
            status: "Ready to connect".into(),
            connected: false,
            voice_conversation: None,
            voice_participants: Vec::new(),
            audio_status: None,
            microphone_available: false,
            muted: true,
            deafened: false,
            toast: None,
            should_scroll: false,
            exit_at: exit_after.map(|duration| Instant::now() + duration),
        }
    }

    fn process_events(&mut self) {
        while let Some(event) = self.runtime.try_recv() {
            match event {
                RuntimeEvent::Network(event) => self.apply_network_event(event),
                RuntimeEvent::ProfileReady {
                    nickname,
                    peer_id,
                    settings,
                } => {
                    self.nickname = nickname;
                    self.onboarding_name = self.nickname.clone();
                    self.own_peer = Some(peer_id);
                    self.settings = settings.clone();
                    self.settings_draft = settings;
                    self.setup_complete = true;
                }
                RuntimeEvent::AudioReady(status) => {
                    self.muted = true;
                    self.deafened = false;
                    self.microphone_available = status.capture_available;
                    let input = status.capture_name.as_deref().unwrap_or("No microphone");
                    let output = status.output_name.as_deref().unwrap_or("Default output");
                    self.audio_status = Some(if status.capture_available {
                        format!("Input: {input} · Output: {output}")
                    } else {
                        format!("Listen only · Output: {output}")
                    });
                    if !status.capture_available {
                        self.toast(
                            "Voice connected in listen-only mode; no microphone is available",
                            false,
                        );
                    }
                }
                RuntimeEvent::AudioUnavailable(reason) => {
                    self.toast(reason, true);
                    self.muted = true;
                    self.microphone_available = false;
                    self.audio_status = Some("Local audio unavailable".into());
                }
                RuntimeEvent::Error(reason) => self.toast(reason, true),
            }
        }
    }

    fn apply_network_event(&mut self, event: NetworkEvent) {
        match event {
            NetworkEvent::Listening {
                endpoint,
                friend_invite,
                community_invite,
            } => {
                self.endpoint = Some(endpoint.clone());
                self.friend_invite = friend_invite;
                self.community_invite = community_invite;
                self.connected = true;
                self.status = format!("Listening on {endpoint}");
                if std::mem::take(&mut self.host_after_setup) {
                    self.open_hosted_room_or_create();
                }
            }
            NetworkEvent::Offline { reason } => {
                self.pending_invite = None;
                self.host_after_setup = false;
                self.opening_room = false;
                self.endpoint = None;
                self.friend_invite.clear();
                self.community_invite = None;
                self.connected = false;
                self.voice_conversation = None;
                self.voice_participants.clear();
                self.audio_status = None;
                self.status = format!("Offline: {reason}");
            }
            NetworkEvent::Connecting => self.status = "Connecting...".into(),
            NetworkEvent::Connected { peer } => {
                self.connected = true;
                self.status = format!("Connected to {}", peer.name);
                if self.pending_invite.as_ref().is_some_and(|(purpose, id)| {
                    *purpose == InvitePurpose::Friend && id == &peer.id
                }) {
                    self.pending_invite = None;
                    self.view = HomeView::Friends;
                    self.conversation = Some(ConversationId::Direct(peer.id));
                }
            }
            NetworkEvent::Disconnected { peer, reason } => {
                self.status = reason.clone();
                if let Some(id) = peer {
                    if let Some(friend) = self.friends.get_mut(&id) {
                        friend.online = false;
                    }
                    let lost_communities: Vec<_> = self
                        .communities
                        .values()
                        .filter(|community| {
                            community.owner == id && self.own_peer.as_ref() != Some(&id)
                        })
                        .map(|community| community.id.clone())
                        .collect();
                    for community in lost_communities {
                        self.communities.remove(&community);
                        if self.view == HomeView::Community(community.clone()) {
                            self.view = HomeView::Friends;
                            self.conversation = None;
                        }
                        if matches!(&self.voice_conversation, Some(ConversationId::Channel { community: active, .. }) if active == &community)
                        {
                            self.voice_conversation = None;
                            self.voice_participants.clear();
                            self.audio_status = None;
                        }
                    }
                } else {
                    self.connected = false;
                    self.voice_conversation = None;
                    self.voice_participants.clear();
                    self.audio_status = None;
                }
            }
            NetworkEvent::CommunityUpdated(snapshot) => {
                let id = snapshot.id.clone();
                self.communities.insert(id.clone(), snapshot);
                if matches!(&self.pending_invite, Some((InvitePurpose::Community { community_id }, _)) if community_id == &id)
                {
                    self.pending_invite = None;
                    self.view = HomeView::Community(id);
                    self.conversation = None;
                }
            }
            NetworkEvent::FriendUpdated(friend) => {
                self.friends.insert(friend.id.clone(), friend);
            }
            NetworkEvent::FriendApproved(_) => {}
            NetworkEvent::HostedCommunityUpdated(definition) => {
                let owner = self
                    .own_peer
                    .clone()
                    .unwrap_or_else(|| PeerId(String::new()));
                let members = self
                    .communities
                    .get(&definition.id)
                    .map(|item| item.members.clone())
                    .unwrap_or_default();
                self.communities.insert(
                    definition.id.clone(),
                    CommunitySnapshot {
                        id: definition.id.clone(),
                        name: definition.name,
                        owner,
                        channels: definition.channels,
                        members,
                    },
                );
                if std::mem::take(&mut self.opening_room) {
                    self.view = HomeView::Community(definition.id);
                    self.conversation = None;
                }
            }
            NetworkEvent::MessageReceived(message) => {
                let conversation = message.conversation.clone();
                let history = self.messages.entry(conversation.clone()).or_default();
                if !history.iter().any(|item| item.id == message.id) {
                    history.push_back(message);
                    trim_history(history);
                }
                // The scroll area follows new messages while pinned to the bottom.
            }
            NetworkEvent::MessageAcknowledged { message_id } => {
                prune_delivery(&mut self.delivery);
                let state = self.message_conversation(&message_id).map_or(
                    DeliveryState::Delivered,
                    |conversation| match conversation {
                        ConversationId::Direct(_) => DeliveryState::Delivered,
                        ConversationId::Channel { .. } => DeliveryState::AcceptedByHost,
                    },
                );
                self.delivery.insert(message_id, state);
            }
            NetworkEvent::MessageFailed { message_id, reason } => {
                prune_delivery(&mut self.delivery);
                self.delivery
                    .insert(message_id, DeliveryState::Failed(reason));
            }
            NetworkEvent::VoiceStateChanged {
                conversation,
                participants,
            } => {
                self.voice_conversation = conversation;
                self.voice_participants = participants;
                if self.voice_conversation.is_none() {
                    self.muted = true;
                    self.deafened = false;
                    self.audio_status = None;
                    self.microphone_available = false;
                }
            }
            NetworkEvent::Error(reason) => {
                self.pending_invite = None;
                self.host_after_setup = false;
                self.opening_room = false;
                self.toast(reason, true);
            }
        }
    }

    fn toast(&mut self, text: impl Into<String>, error: bool) {
        self.toast = Some(Toast {
            text: text.into(),
            error,
            until: Instant::now() + Duration::from_secs(4),
        });
    }

    fn send(&mut self, command: NetworkCommand) {
        if let Err(reason) = self.runtime.send(command) {
            self.toast(reason, true);
        }
    }

    fn send_message(&mut self) {
        let Some(conversation) = self.conversation.clone() else {
            return;
        };
        let text = self.composer.trim().to_owned();
        if text.is_empty() {
            return;
        }
        let id = MessageId::new();
        let optimistic = ChatMessage {
            id: id.clone(),
            conversation: conversation.clone(),
            sender: self
                .own_peer
                .clone()
                .unwrap_or_else(|| PeerId("self".into())),
            sender_name: self.nickname.clone(),
            text: text.clone(),
            timestamp_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
        };
        let history = self.messages.entry(conversation.clone()).or_default();
        history.push_back(optimistic);
        trim_history(history);
        prune_delivery(&mut self.delivery);
        self.delivery.insert(id.clone(), DeliveryState::Sending);
        self.composer.clear();
        self.should_scroll = true;
        if let Err(reason) = self.runtime.send(NetworkCommand::SendMessage {
            message_id: id.clone(),
            conversation,
            text,
        }) {
            self.delivery
                .insert(id, DeliveryState::Failed(reason.clone()));
            self.toast(reason, true);
        }
    }

    fn message_conversation(&self, id: &MessageId) -> Option<ConversationId> {
        self.messages.iter().find_map(|(conversation, history)| {
            history
                .iter()
                .any(|message| &message.id == id)
                .then(|| conversation.clone())
        })
    }

    fn onboarding(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(Frame::new().fill(RAIL))
            .show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space((ui.available_height() - 450.0).max(16.0) * 0.36);
                    ui.allocate_ui_with_layout(
                        Vec2::new(ui.available_width().min(770.0), 390.0),
                        Layout::top_down(Align::Min),
                        |ui| {
                            signal_card(ui, 185.0, |ui| {
                                logo(ui, 36.0);
                                ui.add_space(6.0);
                                ui.label(display("ThisCord", 47.0));
                                ui.label(
                                    RichText::new("Private voice for game night.")
                                        .color(MUTED)
                                        .size(16.0),
                                );
                            });
                            ui.add_space(6.0);
                            Frame::new()
                                .fill(SIDEBAR)
                                .stroke(Stroke::new(1.0_f32, LINE))
                                .corner_radius(18)
                                .inner_margin(Margin::same(23))
                                .show(ui, |ui| {
                                    ui.label(display("Set your display name", 23.0));
                                    ui.label(
                                        RichText::new("This is the name your friends will see.")
                                            .color(MUTED),
                                    );
                                    ui.add_space(4.0);
                                    let response = ui.add_sized(
                                        [ui.available_width(), 42.0],
                                        TextEdit::singleline(&mut self.onboarding_name)
                                            .hint_text("Your name or gamertag")
                                            .char_limit(48),
                                    );
                                    response.widget_info(|| {
                                        egui::WidgetInfo::labeled(
                                            egui::WidgetType::TextEdit,
                                            true,
                                            "Display name",
                                        )
                                    });
                                    if ui.memory(|memory| memory.focused().is_none()) {
                                        response.request_focus();
                                    }
                                    let nickname = self.onboarding_name.trim();
                                    let overlong = nickname.len() > 64;
                                    let valid = !nickname.is_empty() && !overlong;
                                    let enter = response.lost_focus()
                                        && ui.input(|input| input.key_pressed(Key::Enter));
                                    if (ui
                                        .add_enabled(
                                            valid,
                                            primary_button("Continue", [130.0, 39.0]),
                                        )
                                        .clicked()
                                        || enter)
                                        && valid
                                        && let Err(reason) =
                                            self.runtime.create_profile(nickname.to_owned())
                                    {
                                        self.toast(reason, true);
                                    }
                                    if overlong {
                                        ui.label(
                                            RichText::new("Use a shorter display name.").color(RED),
                                        );
                                    }
                                });
                        },
                    );
                });
            });
    }

    fn begin_host(&mut self) {
        if self.endpoint.is_some() {
            self.open_hosted_room_or_create();
        } else {
            self.host_after_setup = true;
            self.dialog = Some(Dialog::Connection);
        }
    }

    fn open_hosted_room_or_create(&mut self) {
        if let Some(room) = self
            .communities
            .values()
            .find(|room| self.own_peer.as_ref() == Some(&room.owner))
        {
            self.view = HomeView::Community(room.id.clone());
            self.conversation = None;
        } else {
            self.dialog = Some(Dialog::CreateCommunity {
                name: String::new(),
            });
        }
    }

    fn community_rail(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("community_rail")
            .exact_width(57.0).resizable(false)
            .frame(Frame::new().fill(RAIL).inner_margin(Margin::symmetric(7, 13)))
            .show(ctx, |ui| {
                ScrollArea::vertical().id_salt("room_rail").show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.spacing_mut().button_padding = Vec2::new(4.0, 5.0);
                        if rail_button(ui, "Home", "Home", matches!(self.view, HomeView::Friends)).clicked() {
                            self.view = HomeView::Friends;
                            self.conversation = None;
                        }
                        ui.add_space(5.0);
                        ui.separator();
                        ui.add_space(5.0);
                        let rooms: Vec<_> = self.communities.values().map(|room| (room.id.clone(), room.name.clone())).collect();
                        for (id, name) in rooms {
                            let selected = matches!(&self.view, HomeView::Community(current) if current == &id);
                            if rail_button(ui, &initial(&name), &name, selected).clicked() {
                                self.view = HomeView::Community(id);
                                self.conversation = None;
                            }
                        }
                        if rail_button(ui, "+", "Host a room", false).clicked() {
                            self.begin_host();
                        }
                        if rail_button(ui, "Join", "Join with an invite", false).clicked() {
                            self.dialog = Some(Dialog::JoinInvite { invite: String::new() });
                        }
                    });
                });
            });
    }

    fn sidebar(&mut self, ctx: &egui::Context) {
        let compact = ctx.screen_rect().width() < 960.0;
        egui::SidePanel::left("channel_sidebar")
            .exact_width(if compact { 170.0 } else { 220.0 })
            .resizable(false)
            .frame(Frame::new().fill(SIDEBAR))
            .show(ctx, |ui| {
                Frame::new()
                    .inner_margin(Margin::symmetric(16, 15))
                    .show(ui, |ui| {
                        ui.label(display("ThisCord", 25.0));
                        ui.add(
                            egui::Label::new(RichText::new(&self.status).color(FAINT).size(11.0))
                                .truncate(),
                        );
                    });
                ui.separator();
                ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    self.account_strip(ui);
                    ui.separator();
                    ui.with_layout(Layout::top_down(Align::Min), |ui| {
                        ScrollArea::vertical()
                            .id_salt("workspace_nav")
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                Frame::new().inner_margin(Margin::symmetric(10, 10)).show(
                                    ui,
                                    |ui| match self.view.clone() {
                                        HomeView::Friends => self.friends_sidebar(ui),
                                        HomeView::Community(id) => self.community_sidebar(ui, &id),
                                    },
                                );
                            });
                    });
                });
            });
    }

    fn friends_sidebar(&mut self, ui: &mut egui::Ui) {
        if nav_row(ui, "Friends", self.conversation.is_none()).clicked() {
            self.conversation = None;
        }
        ui.add_space(14.0);
        ui.horizontal(|ui| {
            field_label(ui, "DIRECT MESSAGES");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.small_button("+").on_hover_text("Add friend").clicked() {
                    self.dialog = Some(Dialog::JoinInvite {
                        invite: String::new(),
                    });
                }
            });
        });
        let friends: Vec<_> = self.friends.values().cloned().collect();
        for friend in friends {
            let conversation = ConversationId::Direct(friend.id.clone());
            let selected = self.conversation.as_ref() == Some(&conversation);
            if person_row(ui, &friend, selected).clicked() {
                self.conversation = Some(conversation);
            }
        }
        self.invite_controls(ui);
    }

    fn community_sidebar(&mut self, ui: &mut egui::Ui, id: &CommunityId) {
        let Some(community) = self.communities.get(id).cloned() else {
            return;
        };
        let is_owner = self.own_peer.as_ref() == Some(&community.owner);
        for kind in [ChannelKind::Text, ChannelKind::Voice] {
            ui.add_space(7.0);
            ui.horizontal(|ui| {
                field_label(
                    ui,
                    if kind == ChannelKind::Text {
                        "TEXT CHANNELS"
                    } else {
                        "VOICE CHANNELS"
                    },
                );
                if is_owner {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .small_button("+")
                            .on_hover_text("Create channel")
                            .clicked()
                        {
                            self.dialog = Some(Dialog::CreateChannel {
                                name: String::new(),
                                kind,
                            });
                        }
                    });
                }
            });
            for channel in community
                .channels
                .iter()
                .filter(|channel| channel.kind == kind)
            {
                let conversation = ConversationId::Channel {
                    community: community.id.clone(),
                    channel: channel.id.clone(),
                };
                let selected = self.conversation.as_ref() == Some(&conversation);
                let label = if kind == ChannelKind::Text {
                    format!("#  {}", channel.name)
                } else if self.voice_conversation.as_ref() == Some(&conversation) {
                    format!("●  {}", channel.name)
                } else {
                    format!("Voice  /  {}", channel.name)
                };
                if nav_row(ui, &label, selected).clicked() {
                    self.conversation = Some(conversation);
                }
            }
        }
        ui.add_space(14.0);
        if !self
            .community_invite
            .as_deref()
            .unwrap_or_default()
            .is_empty()
            && ui.button("Copy community invite").clicked()
        {
            ui.ctx()
                .copy_text(self.community_invite.clone().unwrap_or_default());
            self.toast("Community invite copied", false);
        }
        if is_owner {
            self.invite_controls(ui);
        }
    }

    fn invite_controls(&mut self, ui: &mut egui::Ui) {
        if self.endpoint.is_none() {
            return;
        }
        ui.add_space(14.0);
        field_label(ui, "INVITES");
        if !self.friend_invite.is_empty() && ui.button("Copy friend invite").clicked() {
            ui.ctx().copy_text(self.friend_invite.clone());
            self.toast("Friend invite copied", false);
        }
        ui.horizontal_wrapped(|ui| {
            if ui.button("Refresh invites").clicked() {
                self.send(NetworkCommand::RefreshInvites);
                self.status = "Refreshing invites...".into();
            }
            if ui
                .button(RichText::new("Revoke all invites").color(RED))
                .on_hover_text("Prevents new admissions; existing members stay connected")
                .clicked()
            {
                match self.runtime.send(NetworkCommand::RevokeInvites) {
                    Ok(()) => {
                        // The runtime will also emit Listening with an empty invite set.
                        // Clearing immediately avoids presenting a capability after the
                        // host has requested revocation.
                        self.friend_invite.clear();
                        self.community_invite = None;
                        self.toast(
                            "Outstanding invites revoked; existing members stay connected",
                            false,
                        );
                    }
                    Err(reason) => self.toast(reason, true),
                }
            }
        });
        ui.label(
            RichText::new("Refresh replaces outstanding tokens. Revocation blocks new joins only.")
                .color(FAINT)
                .size(10.0),
        );
    }

    fn account_strip(&mut self, ui: &mut egui::Ui) {
        Frame::new()
            .inner_margin(Margin::symmetric(12, 11))
            .show(ui, |ui| {
                if ui
                    .button("Settings")
                    .on_hover_text("Voice, display name and connection setup")
                    .clicked()
                {
                    self.settings_draft = self.settings.clone();
                    self.dialog = Some(Dialog::Settings);
                }
                ui.horizontal(|ui| {
                    avatar(ui, &self.nickname, self.connected, 28.0);
                    ui.add(
                        egui::Label::new(RichText::new(&self.nickname).color(TEXT).strong())
                            .truncate(),
                    );
                });
            });
    }

    fn voice_dock(&mut self, ctx: &egui::Context) {
        let Some(conversation) = self.voice_conversation.clone() else {
            return;
        };
        egui::TopBottomPanel::bottom("voice_dock")
            .frame(
                Frame::new()
                    .fill(RAIL)
                    .stroke(Stroke::new(1.0_f32, LINE))
                    .inner_margin(Margin::symmetric(18, 9)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    logo(ui, 30.0);
                    ui.vertical(|ui| {
                        let title = self.conversation_title(&conversation);
                        if ui
                            .add_sized(
                                [152.0, 24.0],
                                egui::Button::new(RichText::new(title).color(TEXT).strong())
                                    .truncate()
                                    .frame(false),
                            )
                            .clicked()
                        {
                            self.view = match &conversation {
                                ConversationId::Direct(_) => HomeView::Friends,
                                ConversationId::Channel { community, .. } => {
                                    HomeView::Community(community.clone())
                                }
                            };
                            self.conversation = Some(conversation.clone());
                        }
                        let status = if self.voice_participants.len() < 2 {
                            "Waiting for others"
                        } else {
                            "Voice connected"
                        };
                        ui.label(RichText::new(status).color(TEAL).size(11.0));
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .button(RichText::new("Leave voice").color(RED).strong())
                            .clicked()
                        {
                            self.send(NetworkCommand::LeaveVoice);
                        }
                        if ui
                            .button(if self.deafened { "Undeafen" } else { "Deafen" })
                            .clicked()
                        {
                            let next = !self.deafened;
                            match self.runtime.set_deafened(next) {
                                Ok(()) => self.deafened = next,
                                Err(reason) => self.toast(reason, true),
                            }
                        }
                        let mic = if self.muted { "Unmute" } else { "Mute" };
                        let button = if self.muted {
                            primary_button(mic, [76.0, 34.0])
                        } else {
                            egui::Button::new(mic).min_size(Vec2::new(76.0, 34.0))
                        };
                        if ui
                            .add_enabled(self.microphone_available, button)
                            .on_disabled_hover_text("A default microphone is required to talk")
                            .clicked()
                        {
                            let next = !self.muted;
                            match self.runtime.set_muted(next) {
                                Ok(()) => self.muted = next,
                                Err(reason) => self.toast(reason, true),
                            }
                        }
                        if ui.available_width() > 170.0 {
                            let mode = if self.audio_status.is_none() {
                                "OPENING AUDIO"
                            } else if !self.microphone_available {
                                "MIC UNAVAILABLE"
                            } else if self.muted {
                                "MIC MUTED"
                            } else if self.settings.open_mic {
                                "VOICE ACTIVATION"
                            } else {
                                "HOLD RIGHT CTRL"
                            };
                            ui.label(RichText::new(mode).monospace().color(FAINT).size(11.0))
                                .on_hover_text(
                                    self.audio_status
                                        .as_deref()
                                        .unwrap_or("Opening audio devices"),
                                );
                        }
                    });
                });
            });
    }

    fn chat(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(Frame::new().fill(CHAT))
            .show(ctx, |ui| {
                if let Some(conversation) = self.conversation.clone() {
                    let voice_channel =
                        if let ConversationId::Channel { community, channel } = &conversation {
                            self.communities.get(community).is_some_and(|room| {
                                room.channels.iter().any(|item| {
                                    &item.id == channel && item.kind == ChannelKind::Voice
                                })
                            })
                        } else {
                            false
                        };
                    if voice_channel {
                        self.voice_stage(ui, &conversation);
                    } else {
                        self.conversation_view(ui);
                    }
                } else {
                    match self.view {
                        HomeView::Friends => self.friends_home(ui),
                        HomeView::Community(_) => self.community_home(ui),
                    }
                }
            });
    }

    fn friends_home(&mut self, ui: &mut egui::Ui) {
        ScrollArea::vertical()
            .id_salt("friends_home")
            .show(ui, |ui| {
                Frame::new().inner_margin(Margin::same(24)).show(ui, |ui| {
                    signal_card(ui, 222.0, |ui| {
                        ui.label(display("Rally your crew", 39.0));
                        ui.label(
                            RichText::new("Start a voice room or use an invite from a friend.")
                                .color(MUTED)
                                .size(14.0),
                        );
                        ui.add_space(8.0);
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .add(primary_button("Host a room", [111.0, 38.0]))
                                .clicked()
                            {
                                self.begin_host();
                            }
                            if ui
                                .add(
                                    egui::Button::new("Join with invite")
                                        .min_size(Vec2::new(106.0, 38.0)),
                                )
                                .clicked()
                            {
                                self.dialog = Some(Dialog::JoinInvite {
                                    invite: String::new(),
                                });
                            }
                        });
                        ui.add_space(3.0);
                        let label = if self.friend_invite.is_empty() {
                            "Set up a friend invite"
                        } else {
                            "Copy my friend invite"
                        };
                        if ui
                            .add(egui::Button::new(RichText::new(label).color(TEAL)).frame(false))
                            .clicked()
                        {
                            if self.friend_invite.is_empty() {
                                self.dialog = Some(Dialog::Connection);
                            } else {
                                ui.ctx().copy_text(self.friend_invite.clone());
                                self.toast("Friend invite copied", false);
                            }
                        }
                    });
                    ui.add_space(12.0);
                    ui.label(display("Friends", 26.0));
                    ui.horizontal_wrapped(|ui| {
                        if filter_button(ui, "All", self.friends_filter == FriendsFilter::All)
                            .clicked()
                        {
                            self.friends_filter = FriendsFilter::All;
                        }
                        if filter_button(ui, "Online", self.friends_filter == FriendsFilter::Online)
                            .clicked()
                        {
                            self.friends_filter = FriendsFilter::Online;
                        }
                        ui.add(
                            TextEdit::singleline(&mut self.friend_search)
                                .desired_width(165.0)
                                .hint_text("Find a friend")
                                .char_limit(80),
                        );
                    });
                    ui.add_space(7.0);
                    let query = self.friend_search.trim().to_lowercase();
                    let mut friends: Vec<_> = self
                        .friends
                        .values()
                        .filter(|friend| {
                            (self.friends_filter == FriendsFilter::All || friend.online)
                                && friend.name.to_lowercase().contains(&query)
                        })
                        .cloned()
                        .collect();
                    friends.sort_by_key(|friend| (!friend.online, friend.name.to_lowercase()));
                    if friends.is_empty() {
                        let detail = if self.friends.is_empty() {
                            "Paste a friend’s invite to add them here."
                        } else if !query.is_empty() {
                            "No friends match that search."
                        } else {
                            "Nobody is online right now. Choose All to see your friends."
                        };
                        ui.label(RichText::new(detail).color(FAINT));
                    }
                    for friend in friends {
                        Frame::new()
                            .fill(SIDEBAR)
                            .corner_radius(10)
                            .inner_margin(Margin::symmetric(12, 7))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    avatar(ui, &friend.name, friend.online, 34.0);
                                    ui.allocate_ui_with_layout(
                                        Vec2::new((ui.available_width() - 110.0).max(40.0), 36.0),
                                        Layout::top_down(Align::Min),
                                        |ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(&friend.name)
                                                        .color(TEXT)
                                                        .strong(),
                                                )
                                                .truncate(),
                                            );
                                            ui.label(
                                                RichText::new(if friend.online {
                                                    "Online"
                                                } else {
                                                    "Offline"
                                                })
                                                .color(FAINT)
                                                .size(11.0),
                                            );
                                        },
                                    );
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if ui
                                            .button(if friend.online {
                                                "Message"
                                            } else {
                                                "Reconnect"
                                            })
                                            .clicked()
                                        {
                                            self.conversation =
                                                Some(ConversationId::Direct(friend.id.clone()));
                                            if !friend.online
                                                && let Err(reason) =
                                                    self.runtime.reconnect_friend(friend.id)
                                            {
                                                self.toast(reason, true);
                                            }
                                        }
                                    });
                                });
                            });
                    }
                });
            });
    }

    fn community_home(&mut self, ui: &mut egui::Ui) {
        let HomeView::Community(id) = &self.view else {
            return;
        };
        let Some(room) = self.communities.get(id).cloned() else {
            empty_state(
                ui,
                "Room unavailable",
                "Ask the host for a fresh invite when they return.",
            );
            return;
        };
        Frame::new().inner_margin(Margin::same(24)).show(ui, |ui| {
            signal_card(ui, 210.0, |ui| {
                ui.add(egui::Label::new(display(&room.name, 36.0)).truncate());
                ui.label(
                    RichText::new(format!(
                        "{} {} · Player-hosted room",
                        room.members.len(),
                        if room.members.len() == 1 {
                            "member"
                        } else {
                            "members"
                        }
                    ))
                    .color(MUTED),
                );
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    if self.own_peer.as_ref() == Some(&room.owner)
                        && let Some(invite) = &self.community_invite
                        && !invite.is_empty()
                        && ui.button("Copy room invite").clicked()
                    {
                        ui.ctx().copy_text(invite.clone());
                        self.toast("Room invite copied", false);
                    }
                    if let Some(channel) = room
                        .channels
                        .iter()
                        .find(|channel| channel.kind == ChannelKind::Voice)
                        && ui
                            .add(primary_button("Open voice", [102.0, 38.0]))
                            .clicked()
                    {
                        self.conversation = Some(ConversationId::Channel {
                            community: room.id.clone(),
                            channel: channel.id.clone(),
                        });
                    }
                    if ui.button("Members").clicked() {
                        self.dialog = Some(Dialog::Members(room.id.clone()));
                    }
                });
            });
            ui.add_space(10.0);
            ui.label(display("Channels", 23.0));
            for channel in &room.channels {
                let prefix = if channel.kind == ChannelKind::Text {
                    "#"
                } else {
                    "Voice /"
                };
                if nav_row(ui, &format!("{prefix}  {}", channel.name), false).clicked() {
                    self.conversation = Some(ConversationId::Channel {
                        community: room.id.clone(),
                        channel: channel.id.clone(),
                    });
                }
            }
        });
    }

    fn voice_stage(&mut self, ui: &mut egui::Ui, conversation: &ConversationId) {
        let active = self.voice_conversation.as_ref() == Some(conversation);
        let title = self.conversation_title(conversation);
        Frame::new().inner_margin(Margin::same(24)).show(ui, |ui| {
            signal_card(ui, 210.0, |ui| {
                field_label(ui, if active { "IN VOICE" } else { "VOICE CHANNEL" });
                ui.add(egui::Label::new(display(title.trim_start_matches("# "), 36.0)).truncate());
                ui.label(
                    RichText::new(if !active {
                        "Join when you’re ready to talk."
                    } else if self.voice_participants.len() < 2 {
                        "Waiting for friends to join this channel."
                    } else {
                        "You’re connected to this voice channel."
                    })
                    .color(MUTED),
                );
                ui.add_space(8.0);
                let label = if active { "Leave voice" } else { "Join voice" };
                if ui.add(primary_button(label, [96.0, 38.0])).clicked() {
                    self.send(if active {
                        NetworkCommand::LeaveVoice
                    } else {
                        NetworkCommand::JoinVoice {
                            conversation: conversation.clone(),
                        }
                    });
                }
            });
            if active {
                ui.add_space(8.0);
                ui.label(display("In this call", 23.0));
                ui.horizontal_wrapped(|ui| {
                    for member in &self.voice_participants {
                        let name = self.participant_name(&member.peer);
                        Frame::new()
                            .fill(SIDEBAR)
                            .stroke(Stroke::new(1.0_f32, LINE))
                            .corner_radius(12)
                            .inner_margin(Margin::same(10))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    avatar(ui, name, true, 32.0);
                                    ui.vertical(|ui| {
                                        ui.add(
                                            egui::Label::new(RichText::new(name).strong())
                                                .truncate(),
                                        );
                                        let state = if member.deafened {
                                            "Deafened"
                                        } else if member.muted {
                                            "Muted"
                                        } else {
                                            "Mic enabled"
                                        };
                                        ui.label(RichText::new(state).color(FAINT).size(11.0));
                                    });
                                });
                            });
                    }
                });
            }
        });
    }

    fn participant_name(&self, id: &PeerId) -> &str {
        if self.own_peer.as_ref() == Some(id) {
            return &self.nickname;
        }
        self.friends
            .get(id)
            .or_else(|| {
                self.communities
                    .values()
                    .flat_map(|room| &room.members)
                    .find(|member| &member.id == id)
            })
            .map_or("Participant", |member| member.name.as_str())
    }

    fn open_draft(&mut self, conversation: &ConversationId) {
        if self.composer_for.as_ref() == Some(conversation) {
            return;
        }
        let previous = self.composer_for.replace(conversation.clone());
        let draft = self.drafts.remove(conversation).unwrap_or_default();
        let previous_draft = std::mem::replace(&mut self.composer, draft);
        if let Some(previous) = previous
            && !previous_draft.trim().is_empty()
        {
            self.drafts.insert(previous, previous_draft);
        }
        self.should_scroll = true;
    }

    fn conversation_view(&mut self, ui: &mut egui::Ui) {
        let Some(conversation) = self.conversation.clone() else {
            return;
        };
        self.open_draft(&conversation);
        let title = self.conversation_title(&conversation);
        let peer = match &conversation {
            ConversationId::Direct(id) => self.friends.get(id).cloned(),
            ConversationId::Channel { .. } => None,
        };
        let online = peer.as_ref().is_none_or(|friend| friend.online);
        Frame::new()
            .fill(SIDEBAR)
            .inner_margin(Margin::symmetric(20, 12))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if let Some(friend) = &peer {
                        avatar(ui, &friend.name, friend.online, 37.0);
                    }
                    let header_width = (ui.available_width()
                        - if peer.is_some() { 136.0 } else { 0.0 })
                    .max(100.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(header_width, 46.0),
                        Layout::top_down(Align::Min),
                        |ui| {
                            ui.add(egui::Label::new(display(&title, 23.0)).truncate());
                            let route = match &peer {
                                Some(friend) if friend.online => "Direct connection",
                                Some(_) => "Friend offline",
                                None => "Text channel",
                            };
                            ui.label(RichText::new(route).color(FAINT).size(11.0));
                        },
                    );
                    if let Some(friend) = &peer {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let active = self.voice_conversation.as_ref() == Some(&conversation);
                            if !friend.online && !active {
                                if ui.button("Reconnect").clicked()
                                    && let Err(reason) =
                                        self.runtime.reconnect_friend(friend.id.clone())
                                {
                                    self.toast(reason, true);
                                }
                            } else if active {
                                if ui.button(RichText::new("End call").color(RED)).clicked() {
                                    self.send(NetworkCommand::LeaveVoice);
                                }
                            } else if ui.add(primary_button("Start call", [93.0, 37.0])).clicked() {
                                self.send(NetworkCommand::JoinVoice {
                                    conversation: conversation.clone(),
                                });
                            }
                        });
                    }
                });
            });
        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            Frame::new()
                .inner_margin(Margin::symmetric(18, 14))
                .show(ui, |ui| {
                    Frame::new()
                        .fill(SIDEBAR)
                        .stroke(Stroke::new(1.0_f32, LINE))
                        .corner_radius(12)
                        .inner_margin(Margin::same(9))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                let id = ui.make_persistent_id(("message_input", &conversation));
                                let enter = ui.memory(|memory| memory.has_focus(id))
                                    && ui.input_mut(|input| {
                                        input.consume_key(egui::Modifiers::NONE, Key::Enter)
                                    });
                                let available = (ui.available_width() - 84.0).max(85.0);
                                let response = ui.add_sized(
                                    [available, 38.0],
                                    TextEdit::multiline(&mut self.composer)
                                        .id(id)
                                        .hint_text(if online {
                                            "Write a message"
                                        } else {
                                            "Draft a message while your friend is offline"
                                        })
                                        .desired_rows(1)
                                        .char_limit(4096)
                                        .frame(false),
                                );
                                response.widget_info(|| {
                                    egui::WidgetInfo::labeled(
                                        egui::WidgetType::TextEdit,
                                        true,
                                        "Message composer",
                                    )
                                });
                                let can_send = online && !self.composer.trim().is_empty();
                                if (ui
                                    .add_enabled(can_send, primary_button("Send", [67.0, 36.0]))
                                    .clicked()
                                    || enter)
                                    && can_send
                                {
                                    self.send_message();
                                    response.request_focus();
                                }
                            });
                        });
                });
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                ScrollArea::vertical()
                    .id_salt(("history", &conversation))
                    .stick_to_bottom(true)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let history = self.messages.get(&conversation);
                        if history.is_none_or(VecDeque::is_empty) {
                            empty_state(
                                ui,
                                "Start the conversation",
                                "Send a message below when you’re ready.",
                            );
                        } else if let Some(history) = history {
                            ui.add_space(12.0);
                            for message in history
                                .iter()
                                .skip(history.len().saturating_sub(MAX_RENDERED_MESSAGES))
                            {
                                message_row(ui, message, self.delivery.get(&message.id));
                            }
                        }
                        if self.should_scroll {
                            ui.scroll_to_cursor(Some(Align::BOTTOM));
                        }
                    });
            });
        });
        self.should_scroll = false;
    }

    fn conversation_title(&self, conversation: &ConversationId) -> String {
        match conversation {
            ConversationId::Direct(id) => self
                .friends
                .get(id)
                .map(|p| p.name.clone())
                .unwrap_or_else(|| "Direct message".into()),
            ConversationId::Channel { community, channel } => self
                .communities
                .get(community)
                .and_then(|c| c.channels.iter().find(|item| &item.id == channel))
                .map(|item| format!("# {}", item.name))
                .unwrap_or_else(|| "# channel".into()),
        }
    }

    fn members(&mut self, ui: &mut egui::Ui, id: &CommunityId) -> Option<Dialog> {
        let room = self.communities.get(id)?;
        let is_owner = self.own_peer.as_ref() == Some(&room.owner);
        let mut next = None;
        ScrollArea::vertical().max_height(265.0).show(ui, |ui| {
            for member in &room.members {
                ui.horizontal(|ui| {
                    avatar(ui, &member.name, member.online, 33.0);
                    ui.vertical(|ui| {
                        ui.label(RichText::new(&member.name).color(TEXT).strong());
                        if member.id == room.owner {
                            ui.label(RichText::new("Host").color(AMBER).size(11.0));
                        }
                    });
                    if is_owner && self.own_peer.as_ref() != Some(&member.id) {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.button("Remove").clicked() {
                                next = Some(Dialog::ConfirmKick {
                                    peer: member.id.clone(),
                                    name: member.name.clone(),
                                });
                            }
                        });
                    }
                });
            }
        });
        next
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.dialog.take() else {
            return;
        };
        let title = match &dialog {
            Dialog::CreateCommunity { .. } => "Host a room",
            Dialog::JoinInvite { .. } => "Join with invite",
            Dialog::Members(_) => "Room members",
            Dialog::CreateChannel { .. } => "Create a channel",
            Dialog::Settings => "Settings",
            Dialog::Connection => "Connection setup",
            Dialog::ConfirmKick { .. } => "Remove member",
        };
        let mut close = false;
        let mut next = None;
        let modal = egui::Modal::new(Id::new(("thiscord_dialog", title)))
            .frame(Frame::new().fill(SIDEBAR).stroke(Stroke::new(1.0_f32, LINE))
                .corner_radius(20).inner_margin(Margin::same(24)))
            .show(ctx, |ui| {
                ui.set_width(410.0);
                ui.label(display(title, 29.0));
                ui.add_space(5.0);
                match &mut dialog {
                    Dialog::CreateCommunity { name } => {
                        ui.label(RichText::new("Your friends can join while ThisCord is open on this PC.").color(MUTED));
                        ui.add_space(8.0);
                        field_label(ui, "ROOM NAME");
                        ui.add_sized([ui.available_width(), 38.0], TextEdit::singleline(name).hint_text("Name your room"));
                        ui.add_space(5.0);
                        if ui.add_enabled(!name.trim().is_empty(), primary_button("Create room", [113.0, 38.0])).clicked() {
                            match self.host_command(name.trim().to_owned()) {
                                Ok(command) => match self.runtime.send(command) {
                                    Ok(()) => { self.opening_room = true; close = true; }
                                    Err(reason) => self.toast(reason, true),
                                },
                                Err(reason) => self.toast(reason, true),
                            }
                        }
                    }
                    Dialog::JoinInvite { invite } => {
                        ui.label(RichText::new("Paste an invite for a friend or a room.").color(MUTED));
                        invite_editor(ui, invite, "Paste invite here");
                        let encoded = invite.trim();
                        let decoded = Invite::decode(encoded).ok().filter(|invite| !invite.token.is_empty());
                        if !encoded.is_empty() && decoded.is_none() {
                            ui.label(RichText::new("This invite looks incomplete. Copy the whole invite and try again.").color(RED));
                        }
                        let action = match decoded.as_ref().map(|invite| &invite.purpose) {
                            Some(InvitePurpose::Friend) => "Connect to friend",
                            Some(InvitePurpose::Community { .. }) => "Join room",
                            None => "Connect",
                        };
                        if ui.add_enabled(decoded.is_some(), primary_button(action, [130.0, 38.0])).clicked()
                            && let Some(decoded) = decoded
                        {
                            let invite = encoded.to_owned();
                            let nickname = self.nickname.clone();
                            let command = match &decoded.purpose {
                                InvitePurpose::Friend => NetworkCommand::ConnectFriend { invite, nickname },
                                InvitePurpose::Community { .. } => NetworkCommand::Join { invite, nickname },
                            };
                            match self.runtime.send(command) {
                                Ok(()) => {
                                    self.pending_invite = Some((decoded.purpose, PeerId(decoded.certificate_sha256.to_lowercase())));
                                    close = true;
                                }
                                Err(reason) => self.toast(reason, true),
                            }
                        }
                    }
                    Dialog::Members(id) => { next = self.members(ui, id); }
                    Dialog::CreateChannel { name, kind } => {
                        field_label(ui, "CHANNEL NAME");
                        ui.add_sized([ui.available_width(), 38.0], TextEdit::singleline(name));
                        ui.horizontal(|ui| {
                            ui.selectable_value(kind, ChannelKind::Text, "Text");
                            ui.selectable_value(kind, ChannelKind::Voice, "Voice");
                        });
                        if ui.add_enabled(!name.trim().is_empty(), primary_button("Create channel", [125.0, 38.0])).clicked() {
                            self.send(NetworkCommand::CreateChannel { name: name.trim().to_lowercase().replace(' ', "-"), kind: *kind });
                            close = true;
                        }
                    }
                    Dialog::Settings => {
                        field_label(ui, "DISPLAY NAME");
                        ui.add_sized([ui.available_width(), 36.0], TextEdit::singleline(&mut self.settings_draft.nickname).char_limit(48));
                        ui.add_space(7.0);
                        field_label(ui, "VOICE");
                        ui.checkbox(&mut self.settings_draft.open_mic, "Voice activation");
                        ui.label(RichText::new("With voice activation off, hold Right Ctrl to talk after unmuting.").color(FAINT).size(12.0));
                        ui.add(egui::Slider::new(&mut self.settings_draft.output_volume, 0.0..=1.5).text("Output volume"));
                        ui.add_enabled(self.settings_draft.open_mic, egui::Slider::new(&mut self.settings_draft.input_threshold, 0.001..=0.15).logarithmic(true).text("Mic threshold"));
                        ui.add_space(5.0);
                        ui.horizontal(|ui| {
                            let name = self.settings_draft.nickname.trim();
                            if ui.add_enabled(!name.is_empty() && name.len() <= 64, primary_button("Save changes", [112.0, 38.0])).clicked() {
                                let mut settings = self.settings_draft.clone();
                                settings.nickname = name.to_owned();
                                match self.runtime.update_settings(settings.clone()) {
                                    Ok(()) => {
                                        self.nickname = settings.nickname.clone();
                                        self.settings = settings;
                                        close = true;
                                    }
                                    Err(reason) => self.toast(reason, true),
                                }
                            }
                            if ui.button("Connection setup").clicked() { next = Some(Dialog::Connection); }
                        });
                    }
                    Dialog::Connection => {
                        ui.label(RichText::new("Only the host needs to set up an address. Friends can join with an invite.").color(MUTED));
                        ui.add_space(7.0);
                        field_label(ui, "ADDRESS TO SHARE");
                        ui.add_sized([ui.available_width(), 38.0], TextEdit::singleline(&mut self.advertise).hint_text("192.168.1.10:7462"));
                        if ui.button("Use my LAN address").clicked() {
                            match self.bind_port.trim().parse::<u16>().ok().filter(|port| *port != 0) {
                                Some(port) => match lan_address(port) {
                                    Ok(address) => self.advertise = address.to_string(),
                                    Err(_) => self.toast("Could not detect a LAN address. Enter it manually.", true),
                                },
                                None => self.toast("Enter a UDP port between 1 and 65535.", true),
                            }
                        }
                        ui.label(RichText::new("Same Wi-Fi: use your PC’s LAN address. Over the internet: use your reachable public IP and forward the UDP port to this PC.").color(FAINT).size(12.0));
                        field_label(ui, "LOCAL UDP PORT");
                        ui.add_sized([110.0, 34.0], TextEdit::singleline(&mut self.bind_port));
                        ui.add_space(5.0);
                        ui.horizontal(|ui| {
                            let label = if self.host_after_setup { "Save and continue" } else { "Save connection" };
                            let valid = !self.host_after_setup || !self.advertise.trim().is_empty();
                            if ui.add_enabled(valid, primary_button(label, [126.0, 38.0])).clicked() {
                                match self.runtime.save_connection(self.advertise.trim().into(), self.bind_port.trim().into()) {
                                    Ok(()) => { self.status = "Applying connection settings…".into(); close = true; }
                                    Err(reason) => self.toast(reason, true),
                                }
                            }
                            if self.connected && ui.button("Disconnect").on_hover_text("Close all links and stop hosting").clicked() {
                                self.host_after_setup = false;
                                self.send(NetworkCommand::Disconnect);
                                close = true;
                            }
                        });
                    }
                    Dialog::ConfirmKick { peer, name } => {
                        ui.label(RichText::new(format!("{name} will be removed and their device will be blocked from rejoining.")).color(MUTED));
                        if ui.button(RichText::new("Remove member").color(RED).strong()).clicked() {
                            self.send(NetworkCommand::Kick { peer: peer.clone() });
                            close = true;
                        }
                    }
                }
                ui.add_space(6.0);
                if ui.add(egui::Button::new("Close").frame(false)).clicked() {
                    self.host_after_setup = false;
                    close = true;
                }
            });
        if modal.should_close() {
            self.host_after_setup = false;
            close = true;
        }
        self.dialog = next.or_else(|| (!close).then_some(dialog));
    }

    fn host_command(&self, name: String) -> Result<NetworkCommand, String> {
        let port: u16 = self
            .bind_port
            .trim()
            .parse()
            .map_err(|_| "Bind port must be between 1 and 65535".to_owned())?;
        if self.advertise.trim().is_empty() {
            return Err("Enter an address that other members can reach".into());
        }
        if self.advertise.trim().parse::<SocketAddr>().is_err() {
            return Err("Enter a numeric IPv4 or bracketed IPv6 address with its UDP port".into());
        }
        Ok(NetworkCommand::Host {
            bind: crate::app_runtime::listener_address(port),
            advertise: self.advertise.trim().to_owned(),
            name,
        })
    }

    fn toast_overlay(&mut self, ctx: &egui::Context) {
        let Some(toast) = &self.toast else { return };
        if Instant::now() >= toast.until {
            self.toast = None;
            return;
        }
        egui::Area::new(Id::new("toast"))
            .anchor(Align2::RIGHT_TOP, [-18.0, 18.0])
            .show(ctx, |ui| {
                Frame::new()
                    .fill(SIDEBAR)
                    .stroke(Stroke::new(1.0_f32, if toast.error { RED } else { LINE }))
                    .corner_radius(7.0)
                    .inner_margin(Margin::symmetric(14, 10))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(&toast.text)
                                .color(if toast.error { RED } else { TEXT })
                                .strong(),
                        );
                    });
            });
        ctx.request_repaint_after(Duration::from_millis(250));
    }
}

impl eframe::App for ThisCordApp {
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.runtime.shutdown();
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if let Some(exit_at) = self.exit_at {
            if Instant::now() >= exit_at {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                return;
            }
            ctx.request_repaint_after(exit_at.saturating_duration_since(Instant::now()));
        }
        self.process_events();
        if !self.setup_complete {
            self.onboarding(ctx);
            self.toast_overlay(ctx);
            return;
        }
        self.voice_dock(ctx);
        self.community_rail(ctx);
        self.sidebar(ctx);
        self.chat(ctx);
        self.dialogs(ctx);
        self.toast_overlay(ctx);
    }
}

fn display_family() -> egui::FontFamily {
    egui::FontFamily::Name("display".into())
}

fn lan_address(port: u16) -> std::io::Result<SocketAddr> {
    let socket = std::net::UdpSocket::bind(("0.0.0.0", 0))?;
    // Set a destination to ask the OS which local interface it would use.
    // No packet is sent. The address is from the IPv4 documentation range.
    socket.connect((std::net::Ipv4Addr::new(192, 0, 2, 1), 9))?;
    Ok(SocketAddr::new(socket.local_addr()?.ip(), port))
}

fn display(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text.into())
        .font(FontId::new(size, display_family()))
        .color(TEXT)
}

fn configure_style(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let proportional = fonts
        .families
        .get(&egui::FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let mut display = proportional;
    if let Some(windows) = std::env::var_os("WINDIR") {
        let fonts_dir = std::path::PathBuf::from(windows).join("Fonts");
        if let Ok(bytes) = std::fs::read(fonts_dir.join("segoeui.ttf")) {
            fonts
                .font_data
                .insert("segoe-ui".into(), egui::FontData::from_owned(bytes).into());
            if let Some(body) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
                body.insert(0, "segoe-ui".into());
            }
        }
        if let Ok(bytes) = std::fs::read(fonts_dir.join("bahnschrift.ttf")) {
            fonts.font_data.insert(
                "bahnschrift".into(),
                egui::FontData::from_owned(bytes).into(),
            );
            display.insert(0, "bahnschrift".into());
        }
    }
    fonts.families.insert(display_family(), display);
    ctx.set_fonts(fonts);
    let mut style = (*ctx.style()).clone();
    style.visuals.dark_mode = true;
    style.visuals.panel_fill = CHAT;
    style.visuals.window_fill = SIDEBAR;
    style.visuals.override_text_color = Some(TEXT);
    style.visuals.extreme_bg_color = RAIL;
    style.visuals.faint_bg_color = SIDEBAR;
    style.visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, LINE);
    style.visuals.widgets.inactive.bg_fill = ELEVATED;
    style.visuals.widgets.inactive.weak_bg_fill = ELEVATED;
    style.visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, LINE);
    style.visuals.widgets.hovered.bg_fill = Color32::from_rgb(42, 55, 74);
    style.visuals.widgets.hovered.weak_bg_fill = style.visuals.widgets.hovered.bg_fill;
    style.visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, FAINT);
    style.visuals.widgets.active.bg_fill = ELEVATED;
    style.visuals.widgets.active.bg_stroke = Stroke::new(1.5_f32, AMBER);
    style.visuals.selection.bg_fill = Color32::from_rgb(63, 79, 111);
    for widgets in [
        &mut style.visuals.widgets.inactive,
        &mut style.visuals.widgets.hovered,
        &mut style.visuals.widgets.active,
    ] {
        widgets.corner_radius = egui::CornerRadius::same(8);
    }
    style.spacing.item_spacing = Vec2::new(8.0, 7.0);
    style.spacing.button_padding = Vec2::new(12.0, 7.0);
    style.spacing.interact_size.y = 32.0;
    ctx.set_style(style);
}

fn signal_card(ui: &mut egui::Ui, height: f32, content: impl FnOnce(&mut egui::Ui)) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 18, RAIL);
    painter.rect_stroke(
        rect,
        18,
        Stroke::new(1.0_f32, LINE),
        egui::StrokeKind::Inside,
    );

    if width > 480.0 {
        let left = rect.left() + width * 0.56;
        let field = egui::Rect::from_min_max(
            egui::pos2(left, rect.top() + 19.0),
            rect.right_bottom() - Vec2::new(16.0, 19.0),
        );
        let art = painter.with_clip_rect(field);
        let center = egui::pos2(field.left() + field.width() * 0.61, field.center().y);
        for i in 1..=6 {
            art.circle_stroke(
                center,
                17.0 * i as f32,
                Stroke::new(1.0_f32, Color32::from_rgb(38, 49, 65)),
            );
        }
        for step in [-1.0, 0.0, 1.0] {
            let y = center.y + step * 42.0;
            art.line_segment(
                [egui::pos2(field.left(), y), egui::pos2(field.right(), y)],
                Stroke::new(1.0_f32, Color32::from_rgb(29, 40, 56)),
            );
        }
        let trace = |t: f32, scale: f32| {
            let phase = t * 36.0;
            let envelope = (-(t - 0.57).powi(2) * 23.0).exp();
            let swing = phase.sin() * 0.7 + (phase * 2.34 + 0.4).sin() * 0.3;
            egui::pos2(
                field.left() + t * field.width(),
                center.y + swing * envelope * scale,
            )
        };
        for (scale, color, weight) in [
            (42.0, Color32::from_rgb(100, 69, 58), 7.0_f32),
            (42.0, AMBER, 1.7_f32),
            (16.0, Color32::from_rgb(86, 159, 163), 1.0_f32),
        ] {
            let points = (0..=138)
                .map(|step| trace(step as f32 / 138.0, scale))
                .collect();
            art.add(egui::Shape::line(points, Stroke::new(weight, color)));
        }
        art.circle_filled(trace(0.64, 42.0), 3.0, TEXT);
    }
    let mut content_rect = rect.shrink2(Vec2::new(24.0, 18.0));
    if width > 480.0 {
        content_rect.max.x = rect.left() + (width * 0.55).max(265.0);
    }
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(content_rect)
            .layout(Layout::top_down(Align::Min)),
    );
    child.set_clip_rect(rect.intersect(ui.clip_rect()));
    child.with_layout(Layout::top_down(Align::Min), |ui| {
        ui.add_space(5.0);
        content(ui);
    });
}

fn trim_history(history: &mut VecDeque<ChatMessage>) {
    while history.len() > MAX_RENDERED_MESSAGES * 2 {
        history.pop_front();
    }
}

fn prune_delivery(delivery: &mut HashMap<MessageId, DeliveryState>) {
    if delivery.len() >= 1_000 {
        delivery.retain(|_, state| matches!(state, DeliveryState::Sending));
    }
}

fn field_label(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).color(MUTED).size(10.0).strong());
}

fn primary_button(text: &str, size: [f32; 2]) -> egui::Button<'_> {
    egui::Button::new(RichText::new(text).color(RAIL).strong())
        .fill(AMBER)
        .corner_radius(8)
        .min_size(size.into())
}

fn filter_button(ui: &mut egui::Ui, text: &str, selected: bool) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(text).color(if selected { TEXT } else { MUTED }))
            .truncate()
            .fill(if selected {
                ELEVATED
            } else {
                Color32::TRANSPARENT
            })
            .frame(selected)
            .corner_radius(4.0),
    )
}

fn nav_row(ui: &mut egui::Ui, text: &str, selected: bool) -> egui::Response {
    ui.add_sized(
        [ui.available_width(), 34.0],
        egui::Button::new(RichText::new(text).color(if selected { TEXT } else { MUTED }))
            .fill(if selected {
                ELEVATED
            } else {
                Color32::TRANSPARENT
            })
            .frame(selected)
            .corner_radius(4.0),
    )
}

fn person_row(ui: &mut egui::Ui, person: &PeerSummary, selected: bool) -> egui::Response {
    let response = ui.allocate_response(Vec2::new(ui.available_width(), 42.0), Sense::click());
    let rect = response.rect;
    if selected || response.hovered() {
        ui.painter().rect_filled(rect, 4.0, ELEVATED);
    }
    let center = egui::pos2(rect.left() + 19.0, rect.center().y);
    ui.painter()
        .circle_filled(center, 14.0, avatar_color(&person.name));
    ui.painter().text(
        center,
        Align2::CENTER_CENTER,
        initial(&person.name),
        FontId::proportional(12.0),
        Color32::WHITE,
    );
    ui.painter()
        .circle_filled(egui::pos2(center.x + 10.0, center.y + 10.0), 5.0, SIDEBAR);
    ui.painter().circle_filled(
        egui::pos2(center.x + 10.0, center.y + 10.0),
        3.5,
        if person.online { TEAL } else { FAINT },
    );
    ui.painter().text(
        egui::pos2(rect.left() + 42.0, rect.center().y),
        Align2::LEFT_CENTER,
        &person.name,
        FontId::proportional(13.0),
        if person.online { TEXT } else { FAINT },
    );
    response
}

fn rail_button(ui: &mut egui::Ui, label: &str, tooltip: &str, selected: bool) -> egui::Response {
    let color = if selected { AMBER } else { MUTED };
    ui.add(
        egui::Button::new(RichText::new(label).color(color).size(12.0).strong())
            .min_size(Vec2::splat(41.0))
            .selected(selected)
            .corner_radius(10),
    )
    .on_hover_text(tooltip)
}

fn logo(ui: &mut egui::Ui, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    ui.painter().rect_filled(rect, 9, AMBER);
    let center = rect.center();
    for (index, height) in [0.12, 0.25, 0.42, 0.25, 0.12].into_iter().enumerate() {
        let x = center.x + (index as f32 - 2.0) * size * 0.116;
        ui.painter().line_segment(
            [
                egui::pos2(x, center.y - size * height / 2.0),
                egui::pos2(x, center.y + size * height / 2.0),
            ],
            Stroke::new((size * 0.054).max(1.5), RAIL),
        );
    }
}

fn avatar(ui: &mut egui::Ui, name: &str, online: bool, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    ui.painter()
        .circle_filled(rect.center(), size / 2.0, avatar_color(name));
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        initial(name),
        FontId::proportional(size * 0.4),
        Color32::WHITE,
    );
    ui.painter().circle_filled(
        egui::pos2(rect.right() - 4.0, rect.bottom() - 4.0),
        5.0,
        SIDEBAR,
    );
    ui.painter().circle_filled(
        egui::pos2(rect.right() - 4.0, rect.bottom() - 4.0),
        3.5,
        if online { TEAL } else { FAINT },
    );
}

fn avatar_color(name: &str) -> Color32 {
    let sum = name.bytes().fold(0u32, |acc, byte| {
        acc.wrapping_mul(31).wrapping_add(byte as u32)
    });
    let palette = [
        Color32::from_rgb(86, 82, 130),
        Color32::from_rgb(116, 65, 87),
        Color32::from_rgb(133, 88, 55),
        Color32::from_rgb(48, 89, 120),
        Color32::from_rgb(43, 98, 96),
    ];
    palette[sum as usize % palette.len()]
}

fn initial(name: &str) -> String {
    name.trim()
        .chars()
        .next()
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_else(|| "T".into())
}

fn empty_state(ui: &mut egui::Ui, title: &str, detail: &str) {
    ui.with_layout(Layout::top_down(Align::Center), |ui| {
        ui.add_space((ui.available_height() * 0.22).min(120.0));
        logo(ui, 52.0);
        ui.add_space(14.0);
        ui.heading(RichText::new(title).color(TEXT).size(21.0));
        ui.add_space(5.0);
        ui.label(RichText::new(detail).color(MUTED).size(13.0));
        ui.add_space(12.0);
    });
}

fn message_row(ui: &mut egui::Ui, message: &ChatMessage, delivery: Option<&DeliveryState>) {
    Frame::new()
        .inner_margin(Margin::symmetric(18, 7))
        .show(ui, |ui| {
            ui.horizontal_top(|ui| {
                avatar(ui, &message.sender_name, true, 36.0);
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&message.sender_name).color(TEXT).strong());
                        ui.label(
                            RichText::new(format_time(message.timestamp_ms))
                                .color(FAINT)
                                .size(10.0),
                        );
                        if let Some(delivery) = delivery {
                            let (label, color) = match delivery {
                                DeliveryState::Sending => ("Sending".to_owned(), FAINT),
                                DeliveryState::Delivered => ("Delivered".to_owned(), TEAL),
                                DeliveryState::AcceptedByHost => {
                                    ("Accepted by host".to_owned(), TEAL)
                                }
                                DeliveryState::Failed(reason) => (format!("Failed: {reason}"), RED),
                            };
                            ui.label(RichText::new(label).color(color).size(11.0));
                        }
                    });
                    ui.label(
                        RichText::new(&message.text)
                            .color(Color32::from_rgb(219, 222, 225))
                            .size(14.0),
                    );
                });
            });
        });
}

fn format_time(timestamp_ms: u64) -> String {
    let total_minutes = (timestamp_ms / 60_000) % (24 * 60);
    let hour = total_minutes / 60;
    let minute = total_minutes % 60;
    format!("{hour:02}:{minute:02} UTC")
}

fn invite_editor(ui: &mut egui::Ui, invite: &mut String, hint: &str) {
    ui.add_space(12.0);
    let response = ui.add_sized(
        [ui.available_width(), 76.0],
        TextEdit::multiline(invite)
            .hint_text(hint)
            .desired_rows(3)
            .char_limit(4096),
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::TextEdit, true, "Invite"));
    ui.add_space(10.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_is_bounded() {
        let conversation = ConversationId::Direct(PeerId("peer".into()));
        let mut history = VecDeque::new();
        for index in 0..1_000 {
            history.push_back(ChatMessage {
                id: MessageId(index.to_string()),
                conversation: conversation.clone(),
                sender: PeerId("peer".into()),
                sender_name: "Peer".into(),
                text: "message".into(),
                timestamp_ms: 0,
            });
        }
        trim_history(&mut history);
        assert_eq!(history.len(), MAX_RENDERED_MESSAGES * 2);
        assert_eq!(history.front().unwrap().id.0, "400");
    }
}
