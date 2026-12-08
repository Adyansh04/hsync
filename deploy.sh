#!/usr/bin/env bash
# Build and install hsync here and on <ssh-alias>; each machine builds against its own glibc.
set -euo pipefail
peer=${1:?usage: deploy.sh <ssh-alias>}
cd "$(dirname "$0")"
cargo build --release
install -m 755 target/release/hsync ~/.local/bin/hsync
rsync -a --delete --exclude target --exclude .git ./ "$peer:tools/hsync/"
ssh "$peer" 'export PATH=$HOME/.cargo/bin:$PATH; cd ~/tools/hsync && cargo build --release -q && install -m 755 target/release/hsync ~/.local/bin/hsync && ~/.local/bin/hsync --version'
