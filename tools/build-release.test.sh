#!/usr/bin/env bash
# Runs tools/build-release.sh in a folder with a space in its name. The app itself is replaced by a tiny
# crate and npm, npx (tauri bundle) by stand-ins, so this takes seconds; cargo and rustc are the real ones.
set -euo pipefail
TOOLS="$(cd "$(dirname "$0")" && pwd)"
TMP="$(cd "$(mktemp -d)" && pwd -P)"; trap 'rm -rf "$TMP"' EXIT
REPO="$TMP/my code/armillary"; BIN="$TMP/bin"
mkdir -p "$REPO/tools" "$REPO/app/src-tauri/src" "$REPO/tauri/src" "$BIN"
cp "$TOOLS/build-release.sh" "$TOOLS/check-release-flags.sh" "$REPO/tools/"
printf '[package]\nname = "tauri"\nversion = "0.0.0"\nedition = "2021"\n[features]\ncustom-protocol = []\n' > "$REPO/tauri/Cargo.toml"
printf '[package]\nname = "orrery-app"\nversion = "0.0.0"\nedition = "2021"\n[dependencies]\ntauri = { path = "../../tauri" }\n[workspace]\n' > "$REPO/app/src-tauri/Cargo.toml"
# file!() in a crate outside the app's own folder is a full path, which is what the flags must rewrite.
printf 'pub fn source() -> &'"'"'static str { file!() }\n' > "$REPO/tauri/src/lib.rs"
printf 'fn main() { println!("{} {}", tauri::source(), cfg!(caller_flag)); }\n' > "$REPO/app/src-tauri/src/main.rs"
printf '#!/bin/sh\nmkdir -p dist/assets && echo VITE_ARMILLARY_EXPORT > dist/assets/index.js\n' > "$BIN/npm"
printf '#!/bin/sh\nm=src-tauri/target/release/bundle/macos/Armillary.app/Contents/MacOS\nmkdir -p "$m" && cp src-tauri/target/release/orrery-app "$m/"\n' > "$BIN/npx"
chmod +x "$BIN/npm" "$BIN/npx"

unset CARGO_TARGET_DIR CARGO_ENCODED_RUSTFLAGS
PATH="$BIN:$PATH" RUSTFLAGS=" --cfg  caller_flag " bash "$REPO/tools/build-release.sh" "$TMP/out" > "$TMP/log" 2>&1 ||
  { cat "$TMP/log"; echo "FAIL: the release script stops in a folder with a space" >&2; exit 1; }
got="$("$TMP/out/Armillary.app/Contents/MacOS/orrery-app")"
case "$got" in
  "armillary/tauri/src/lib.rs true") echo "ok: built in a folder with a space, the caller's RUSTFLAGS kept: $got" ;;
  *) echo "FAIL: the binary names the build folder, or the caller's RUSTFLAGS were dropped: $got" >&2; exit 1 ;;
esac

# Encoded flags that the caller set to nothing switch RUSTFLAGS off, as they do for cargo itself.
# The out-dir is relative this time, so it belongs in the folder the script is started from.
cd "$TMP"
PATH="$BIN:$PATH" CARGO_ENCODED_RUSTFLAGS="" RUSTFLAGS="--no-such-flag" bash "$REPO/tools/build-release.sh" out2 > "$TMP/log" 2>&1 ||
  { cat "$TMP/log"; echo "FAIL: RUSTFLAGS came back although CARGO_ENCODED_RUSTFLAGS is empty" >&2; exit 1; }
[ -d "$TMP/out2/Armillary.app" ] || { echo "FAIL: a relative out-dir is not in the folder the script was started from" >&2; exit 1; }
echo "ok: empty CARGO_ENCODED_RUSTFLAGS switches RUSTFLAGS off, a relative out-dir is kept"
