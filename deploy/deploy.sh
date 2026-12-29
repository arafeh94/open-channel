#!/bin/bash
# Builds for ocivm0 (ARM Linux) on this PC and installs it there. Once before: python -m venv .build-venv, pip install ziglang cargo-zigbuild in it, rustup target add aarch64-unknown-linux-musl
set -euo pipefail
cd "$(dirname "$0")/.."; open_channel_target=aarch64-unknown-linux-musl
PATH="$PWD/.build-venv/Scripts:$PATH"
export CARGO_ZIGBUILD_ZIG_PATH="$(cygpath -m "$PWD/.build-venv/Lib/site-packages/ziglang/zig.exe")"
( cd server && cargo-zigbuild zigbuild --release --locked --target $open_channel_target )
tar cf - -C "$PWD/server/target/$open_channel_target/release" open-channel -C "$PWD/deploy" setup.sh setup-database.sh open-channel-admin open-channel.service open-channel.caddy |
  ssh ocivm0 'rm -rf ~/open-channel-deploy && mkdir ~/open-channel-deploy && cd ~/open-channel-deploy && tar xf - && bash setup.sh'
