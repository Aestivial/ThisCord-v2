# Changelog

All notable changes to ThisCord are documented here. This project follows
[Semantic Versioning](https://semver.org/).

## [2.0.0] - Unreleased

### Added

- Fresh native Windows desktop application built with Rust and eframe/egui.
- Direct friend connections for text messages and voice calls.
- Client-hosted communities with text and voice channels and an eight-person
  limit.
- TLS 1.3 QUIC transport with certificate-pinned, capability-based invites.
- Windows DPAPI protection for the persistent certificate identity and local
  profile data.
- Independent Opus voice capture, encoding, jitter handling, and playback.
- Reproducible Windows packaging checks, a privacy scan, and CI validation.
- Host-visible invite refresh and revoke controls, with documented reusable
  community invitations and future-admission-only revocation.
- Bounded invite decoding and strict validation of version, numeric IP socket
  address, certificate pin, capability token, and community identifier.
- Disconnect now closes links and the UDP listener, clears advertised invites,
  and requires an explicit connection-settings save to listen again.
- Hosted communities now broadcast a voice-state departure when a member link
  closes, so remaining members remove that participant.
- Endpoint settings and invites now accept numeric IPv4 or bracketed IPv6
  socket addresses only.

This remains the prerelease titled **ThisCord v2.0.0 — first public test
build**. The final artifact checksum, clean-machine result, LAN/WAN and
microphone matrix, and 30-minute call continuity evidence remain pending in the
release checklist.
