# ThisCord

ThisCord 2 is a small, native Windows desktop chat and voice app for people who
want to connect directly. It provides friend DMs and calls plus private,
client-hosted communities with text and voice channels for up to eight people.
The interface is built with Rust and eframe/egui; connections use QUIC over UDP.

This is a focused Discord-like app, not a claim of complete Discord feature
parity. There is no account service, global user directory, cloud history,
STUN/TURN relay, or guaranteed connection through carrier-grade NAT (CGNAT).

## Connect

ThisCord also ships a voice-only terminal build for Windows. It accepts the
same v2 invites as the desktop app and can host a direct call or a group
of up to eight people.

**Terminal quick start:** open `ThisCord-TUI.exe`, enter a display name, and
press **1** to invite a friend, **2** to host a group, or **3** to paste an
invite. Press **M** to unmute, then hold **Right Ctrl** to talk. Press **O** for
voice activation, **D** to deafen, and **Esc** to leave. Group calls run through
the player hosting the room. [Terminal guide](docs/TERMINAL.md)

Every connection starts with an invite created by the person hosting it. An
invite contains a reachable endpoint, a pinned certificate fingerprint, and a
short-lived capability token.

1. Choose a display name on first launch.
2. Open **Connection setup** and enter the numeric IP socket address other people can reach.
3. On a LAN, use the host computer's LAN IP and UDP port `7462` by default.
4. Across the internet, forward the selected UDP port to the host computer and
   advertise the public IP and the same port, for example
   `203.0.113.10:7462`.
5. Create a friend or community invite and send it through a trusted channel.
   Invites expire after 15 minutes. Hosts can use **Refresh invites** to replace
   outstanding tokens or **Revoke all invites** to invalidate them immediately.

Endpoints are numeric IPv4 addresses such as `203.0.113.10:7462`, or bracketed
IPv6 addresses such as `[2001:db8::1]:7462`. Host names are deliberately not
accepted in endpoint settings or invites.

Community invites are reusable until they expire or are revoked, so the same
community invite can admit more than one eligible member. Revocation prevents
new admissions only; it does not disconnect members who are already connected.

Community availability depends on its host being online. The host routes
community messages and voice and can access that plaintext. Direct messages and
calls travel only over the authenticated connection to the invited friend.
Read [Security and privacy](docs/SECURITY-MODEL.md) before relying on ThisCord
for sensitive communication.

**Disconnect** closes this device's active links and UDP listener, clears its
advertised endpoint and invites, and takes hosted communities offline. To listen
again, save the connection settings explicitly; ThisCord then starts a new
listener.

## Build on Windows

Requirements:

- 64-bit Windows 10 or 11
- Rust stable with the `x86_64-pc-windows-msvc` target
- Visual Studio Build Tools with the MSVC C++ workload and Windows SDK
- CMake (required by the maintained `opusic-sys` native Opus dependency)

```powershell
cargo fmt --check
cargo test --locked --all-targets
cargo clippy --locked --all-targets -- -D warnings
cargo build --locked --release --target x86_64-pc-windows-msvc
```

For a clean distributable build, run:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\package-windows.ps1
```

The script validates the source allowlist, builds with the static MSVC runtime,
runs the version and real-UI smoke checks, scans the executable for local build
paths, and writes `dist\ThisCord.exe` plus `dist\SHA256SUMS.txt`. The public
`2.0.0` build is a prerelease for testing, not a stable-release claim.

See [Building and testing](docs/BUILDING.md), the
[architecture](docs/ARCHITECTURE.md), and the
[release checklist](docs/RELEASE-CHECKLIST.md) for details.

## License

Apache License 2.0. See [LICENSE](LICENSE).
