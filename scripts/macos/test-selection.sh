#!/bin/sh
# Run on a macOS desktop with Accessibility permission for the test processes.
set -eu
cd "$(dirname "$0")/../.."
pnpm build
target_dir=${CARGO_TARGET_DIR:-"$PWD/src-tauri/target/selection-regression"}
TAURI_CONFIG='{"identifier":"top.xylitol.textgo.selection-regression","plugins":{"deep-link":{"desktop":{"schemes":["textgo-selection-regression"]}}}}' \
  cargo build --locked --manifest-path src-tauri/Cargo.toml --target-dir "$target_dir" --features tauri/custom-protocol --bin TextGO
swiftc scripts/macos/SelectionRegression.swift -o "$target_dir/selection-regression-test"
"$target_dir/selection-regression-test" "$target_dir/debug/TextGO"
