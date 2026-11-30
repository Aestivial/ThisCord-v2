# ThisCord voice terminal

Run `ThisCord-TUI.exe` in a Windows terminal or double-click it to open a
console. The terminal build uses the same encrypted QUIC voice protocol, Opus
loss recovery, and protected local profile as the desktop app. Close the
desktop app before using its profile in the terminal. Use a separate
`--data-dir` and `--bind-port` to run both on one computer.

## Start talking

- **1 · Invite a friend.** Set your host address if prompted. Press **C** to
  copy the invite and share it privately. The terminal enters voice when your
  friend connects. A friend on the desktop app uses **Start call**.
- **2 · Host a group.** Set your address, then name the room or accept
  **Game night**. The host enters the first voice channel automatically.
  Press **C** to copy the room invite. Up to eight people can join, including
  the host. Everyone routes group audio through the hosting player's PC.
- **3 · Join an invite.** Paste a friend or room invite and press **Enter**.
  **Ctrl+V** also reads the clipboard. An admitted terminal player enters the
  direct call or the room's first voice channel. A desktop player chooses the
  same voice channel and clicks **Join voice**.
- **4 · Saved friends.** Use the arrow keys and **Enter** to call a connected
  friend or reconnect to their saved address.

Calls start muted. Press **M** to unmute and hold **Right Ctrl** to talk while
the game has focus. **O** switches between push-to-talk and voice activation.
**D** toggles deafen, **Esc** leaves, and **Ctrl+C** quits. Hosts can press
**R** for fresh invites. Refreshing invalidates outstanding invites for new
joins, and leaves current participants connected.

## Host reachability

Only the host needs to enter an address. On the same LAN, press **F2** to fill
the IPv4 address detected from the computer's default route. Check it if the
PC has a VPN or multiple network adapters. Press **5** on the home screen to
change an existing host address. Over the internet, forward UDP
`7462` to the host PC and enter its reachable public IP and port. For IPv6,
enter a bracketed address and port, and allow the UDP port in the firewall.
Connections behind CGNAT or on a UDP-blocking network may need a different
host. See [network setup](USER-GUIDE.md) and [trust boundaries](SECURITY-MODEL.md).

## Build on Windows

```powershell
cargo build --locked --release --no-default-features --features terminal --bin thiscord-tui --target x86_64-pc-windows-msvc
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\package-windows.ps1 -TerminalOnly
```

The packager creates `dist-tui\ThisCord-TUI.exe` and its SHA-256 checksum. The
terminal-only build excludes eframe and the desktop renderer.
