# ThisCord 2 implementation plan

## Goal and product boundary

Build a fresh, efficient Windows desktop app for small trusted groups. The core
experience is direct friend DMs and calls, plus one person hosting a private
community with text and voice channels for at most eight people. This plan does
not reuse the original ThisCord implementation or protocol.

The first release deliberately excludes accounts, global discovery, bots,
screen sharing, video, moderation automation, cloud storage, STUN/TURN, and
managed relay infrastructure. A host must provide a reachable UDP endpoint.

## Chosen architecture

- **Desktop:** Rust with eframe/egui and the glow renderer. The binary is native,
  retains only bounded UI history, and keeps network and audio work away from
  the UI thread.
- **Transport:** Quinn QUIC over UDP with TLS 1.3 and ALPN `thiscord/2`.
  Reliable streams carry admission, control state, and chat. QUIC datagrams
  carry time-sensitive voice frames, which may be dropped rather than delayed.
- **Identity:** each installation creates an Ed25519 certificate identity. The
  peer ID is the SHA-256 fingerprint of that certificate. Windows DPAPI protects
  the identity and local profile at rest for the current Windows user.
- **Invites:** URL-safe encoded invites carry a protocol version, reachable
  endpoint, certificate fingerprint, purpose, and random 256-bit capability.
  The host stores only a hash of each live token. Tokens expire after 15 minutes
  and can be refreshed or revoked. Community capabilities are reusable before
  expiry; refresh or revocation affects new admissions, not current members.
- **Audio:** CPAL connects to native audio devices. Opus 0.4 with its maintained
  `opusic-sys` backend targets mono speech at 24 kbit/s in 20 ms frames. Capture,
  encode, network send/receive, jitter handling, decode, and playback are
  independent bounded stages so a slow stage cannot stall the UI.
- **Persistence:** local contacts, bounded message history, nickname, settings,
  and hosted-community definition are stored locally. A community remains
  available only while its host is running and reachable.

## Routing and privacy decisions

Direct conversations use the authenticated connection to the named friend.
Peer identity comes from the presented certificate, not a claimed sender field.
The community host authenticates members, enforces membership and channel
limits, accepts community messages, and routes community text and voice.
Consequently the host can access community plaintext. Product copy must never
claim blanket end-to-end encryption or that no third party can ever access all
content.

No cloud service learns the social graph because no cloud service is part of
the design. Network peers and community hosts necessarily learn connection IPs.
Anyone holding a valid, unexpired invite can attempt admission, so invites are
secrets and should be shared through a trusted channel.

## Work sequence and acceptance gates

1. Define bounded public models, control JSON, fixed binary voice framing,
   protocol versions, and rejection behavior. Add malformed, truncated,
   oversized, and unknown-version tests.
2. Implement certificate identity, DPAPI persistence, atomic file replacement,
   and restart tests.
3. Implement QUIC admission, pin verification, token expiry/revocation, sender
   attribution, direct routing, host community routing, acknowledgements,
   authorization checks, and bounded queues.
4. Implement CPAL/Opus audio as independent bounded workers, including mute,
   deafen, device loss, packet loss, reordering, and teardown behavior.
5. Connect the runtime to the egui product flow: onboarding, connection setup,
   friends, DMs, calls, communities, channels, message state, membership, and
   settings.
6. Pass formatting, unit, public-API integration, Clippy, release build, real-UI
   smoke, privacy, and clean-machine checks.
7. Exercise three clients across both LAN and separate internet connections.
   Record latency, CPU, memory, binary size, audio continuity, and failure
   behavior. Publish only the evidence actually observed.

## Required negative tests

- wrong certificate pin and invalid certificate signature;
- expired, revoked, wrong-purpose, malformed, and banned-identity invite;
- reusable community invite accepted for multiple eligible peers before expiry;
- sender spoofing and cross-conversation or cross-channel injection;
- unauthorized channel creation, kick, and community state changes;
- overlong nickname/message/control frame and oversized voice datagram;
- ninth community participant rejection;
- voice from a user outside the active conversation;
- deafen suppressing local playback without muting or blocking other members;
- disconnect, host exit, device loss, queue saturation, and app restart.

## Release evidence still required

Architecture is not release evidence. The release owner must fill every pending
field in `docs/RELEASE-CHECKLIST.md` from a clean final tree and attach the exact
commands/results to the release notes. A passing localhost test does not prove
public-internet reachability or acceptable voice quality.
