#!/bin/sh
# Type-checks the Windows build from Linux, so a Linux-side change can't silently break Windows.
# Needs: rustup target add x86_64-pc-windows-gnu; zig (C compiler for ring); llvm-windres (Tauri's resources).
# Usage: scripts/wincheck.sh [cargo check args], e.g. scripts/wincheck.sh --workspace --tests --bins
# A check, not a build: the real Windows build is MSVC and runs in CI.
set -e
cd "$(dirname "$0")/.."
command -v zig >/dev/null || { echo "zig not found (pacman -S zig, or pip install ziglang)"; exit 1; }
wrap="target/wincheck/zcc"
mkdir -p target/wincheck
# cc-rs passes --target=x86_64-pc-windows-gnu, which zig can't parse; zig gets its own -target instead.
cat > "$wrap" <<'SH'
#!/bin/sh
for a in "$@"; do shift; case "$a" in --target=*|-target) ;; *) set -- "$@" "$a";; esac; done
exec zig cc -target x86_64-windows-gnu "$@"
SH
printf '#!/bin/sh\nexec zig ar "$@"\n' > target/wincheck/zar
chmod +x "$wrap" target/wincheck/zar
# tauri-build wants the bundled overlay to exist.
mkdir -p target/release && [ -e target/release/OnScreenLyrics.exe ] || touch target/release/OnScreenLyrics.exe
export CC_x86_64_pc_windows_gnu="$PWD/$wrap" AR_x86_64_pc_windows_gnu="$PWD/target/wincheck/zar" RC_x86_64_pc_windows_gnu=llvm-windres
[ $# -eq 0 ] && set -- --workspace
CARGO_TARGET_DIR=target/wincheck exec cargo check --target x86_64-pc-windows-gnu "$@"
