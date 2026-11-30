# Release checklist

This evidence applies to the uncommitted v2.0.0 release-correction working
tree checked on 2026-09-20. It is not a release approval. The proposed GitHub
prerelease title remains **ThisCord v2.0.0 — first public test build**.

## Source and toolchain

- Commit SHA: **UNVERIFIED** — no release commit has been created.
- Clean source tree: **UNVERIFIED** — the release-correction source is
  intentionally uncommitted pending reviewer/Astra handling.
- Rust version and host: **PASSED** — `rustc 1.97.1`,
  `x86_64-pc-windows-msvc`; Cargo `1.97.1`.
- CMake version: **PASSED** — `4.4.2`.
- `Cargo.lock` unchanged by locked checks: **PASSED** — all build, test, and
  Clippy commands used `--locked`.
- Dependency/security audit and advisory disposition: **PASSED with two
  maintenance warnings** — `cargo audit --no-fetch --file Cargo.lock` found no
  known vulnerabilities; transitive `paste 1.0.15` and `ttf-parser 0.25.1`
  are reported unmaintained.

## Automated verification

- `cargo fmt --check`: **PASSED**.
- `cargo test --locked --all-targets`: **PASSED** — 22 library tests, 3 CLI
  tests, and 11 localhost QUIC integration tests.
- public-API multi-peer QUIC integration tests: **PASSED** — includes reusable
  invitations, actual Opus packets, room isolation, host deafen forwarding,
  closed-member voice departure, listener shutdown, and reconnect persistence.
- `cargo clippy --locked --all-targets -- -D warnings`: **PASSED**.
- locked static-CRT release build: **PASSED** — fresh
  `scripts/package-windows.ps1` package build with `+crt-static`.
- isolated real-UI `--smoke-test`: **PASSED** — package script and independent
  normal UI smoke close both returned exit code 0.
- `--audio-check` on this machine: **PASSED for output / UNVERIFIED for
  microphone** — Realtek output stayed available; no default microphone was
  present, so this was a listen-only check.
- privacy allowlist and executable path scan: **PASSED** — package scan and
  independent `scripts/privacy-scan.ps1` each passed 28 candidates.

## Adversarial protocol verification

- wrong pin and invalid signature rejected: **UNVERIFIED as a pair** — the
  integration suite verifies a wrong pin; no separate invalid-signature case
  was observed in this evidence set.
- expired/revoked/wrong-purpose/malformed/banned-identity invite rejected:
  **PASSED** — `expired_capability_is_not_live` and
  `bad_pin_wrong_purpose_malformed_and_revoked_invites_are_rejected` passed.
- bounded invite decode and numeric endpoint validation: **PASSED** — model
  tests cover encoded and decoded size caps, malformed fields, IPv4/IPv6, and
  hostname/unspecified-address rejection.
- reusable community invite accepted for multiple eligible peers before expiry:
  **PASSED** — `reusable_community_invite_accepts_two_local_peers` passed.
- refresh/revoke controls tested; revocation documented as future-admission-only:
  **UNVERIFIED as a pair** — revoke is covered; a separate refresh-control
  interaction was not observed.
- spoofed sender and unauthorized conversation/channel action rejected:
  **UNVERIFIED** — not rerun as an explicit named regression in this evidence
  pass.
- malformed/truncated/oversized/unknown-version frames rejected:
  **UNVERIFIED as a full set** — bounded voice and invite parsing tests passed,
  but this exact complete matrix was not independently recorded.
- ninth community participant rejected: **UNVERIFIED** — no explicit
  nine-peer regression was rerun.
- voice loss, reordering, stale stream, wrong channel, mute, and deafen behavior:
  **PASSED in the automated coverage observed** — audio jitter tests plus the
  three-peer room-isolation/deafen integration test passed.
- disconnect, host exit, restart persistence, and bounded queue behavior:
  **UNVERIFIED as a full set** — disconnect, host exit, and restart persistence
  passed; no separate bounded-queue saturation result was recorded.

## Real-world verification

- clean Windows 10 launch: **UNVERIFIED**.
- clean Windows 11 launch: **UNVERIFIED**.
- three-client LAN text and voice lifecycle: **UNVERIFIED** — the three-peer
  test is localhost QUIC, not separate LAN devices.
- separate-network text and voice with manual UDP forwarding: **UNVERIFIED**.
- CGNAT/no-forward failure shown clearly to the user: **UNVERIFIED** — product
  copy discloses the limitation, but no external-network exercise is recorded.
- community host plaintext/access limitation reviewed in product copy:
  **PASSED** — README and security model disclose host plaintext access.

## Measurements

- `ThisCord.exe` SHA-256: **PASSED** —
  `aadfafa465a0ed58dd9665017fd47af44091256eff4a566855e6b5d82fbbe028`;
  independently matched `dist/SHA256SUMS.txt`.
- executable size: **PASSED** — `7,453,184` bytes.
- idle memory and CPU: **UNVERIFIED**.
- two-person active-call memory and CPU: **UNVERIFIED**.
- UI startup time: **UNVERIFIED**.
- measured mouth-to-ear latency and method: **UNVERIFIED**.
- 30-minute call continuity, loss, and recovery observations: **UNVERIFIED**.

## Release actions

- `CHANGELOG.md` date and verified facts updated: **UNVERIFIED for date / PASSED
  for facts** — it remains `Unreleased` until the release owner assigns a date;
  the correction behavior and prerelease limitations are documented.
- release notes contain limitations and no unsupported performance/security
  claims: **PASSED** — changelog, README, and security model retain the direct
  networking, host-plaintext, and prerelease limitations.
- `dist` contains only `ThisCord.exe` and `SHA256SUMS.txt`: **PASSED**.
- checksum independently verified: **PASSED** — recomputed SHA-256 matches the
  checksum file.
- PE metadata: **PASSED** — FileVersion and ProductVersion are both `2.0.0`.
- PE imports: **PASSED** — `dumpbin /imports` lists Windows system DLLs only;
  no dynamic MSVC runtime DLL is listed.
- tag points to the verified commit: **UNVERIFIED** — no tag was created.
- GitHub release artifact downloaded and smoke-tested: **UNVERIFIED** — no
  release was created or uploaded.

Publishing, tagging, uploading, and committing remain release-owner actions.
