# Building and testing

## Toolchain

Use 64-bit Windows with current Rust stable, the MSVC target, Visual Studio
Build Tools with C++, a Windows SDK, and CMake. CMake is required to build the
native Opus library used through `opusic-sys`.

```powershell
rustup target add x86_64-pc-windows-msvc
cmake --version
rustc --version
cargo --version
```

Dependencies are pinned by `Cargo.lock`; all validation and packaging commands
use `--locked`.

## Developer checks

Run these from the repository root:

```powershell
cargo fmt --check
cargo test --locked --all-targets
cargo clippy --locked --all-targets -- -D warnings
cargo build --locked --release --target x86_64-pc-windows-msvc
```

The public-API integration tests open real localhost QUIC connections. They do
not require a public port or external network, and they do not establish
internet reachability.

## Executable checks

```powershell
.\target\x86_64-pc-windows-msvc\release\thiscord.exe --version
.\target\x86_64-pc-windows-msvc\release\thiscord.exe --smoke-test --data-dir .\tmp-smoke
.\target\x86_64-pc-windows-msvc\release\thiscord.exe --audio-check
```

`--smoke-test` launches the real native UI with isolated data and requests a
clean close after about two seconds. `--audio-check` starts the audio engine
muted and deafened, reports capture/output availability, and does not record or
write audio. Audio-device absence may be informational on a listen-only system;
the release checklist requires a separate real-device call test.

## Packaging

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\package-windows.ps1
```

The packager first runs `scripts/privacy-scan.ps1`. It uses an allowlist of
source-controlled project paths and reports only offending file paths, never the
matched content. Build output, local tools, Codex state, logs, identity/profile
files, and local data are excluded from source control and are not package
inputs.

For paths that can contain spaces, packaging uses Cargo's encoded rustflags
environment channel to remap the repository to `/src` and Cargo home to `/cargo`
inside compiler metadata. It then checks the executable for the original paths.
Only `ThisCord.exe` and `SHA256SUMS.txt` are written to `dist`.
