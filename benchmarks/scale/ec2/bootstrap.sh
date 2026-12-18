#!/usr/bin/env bash
# One-time host bootstrap for the scale suite on a fresh AL2023 box (tested on
# r6id.metal). Idempotent-ish: re-running skips finished steps.
#   - RAID-0 every "Instance Storage" NVMe disk -> XFS at /nvme
#   - toolchain: gcc/clang/rustup 1.90/python3.11 (bench.py's sqlite-ext backend)
set -euxo pipefail
NV=/nvme

sudo dnf install -y -q git gcc gcc-c++ make clang pkgconfig mdadm xfsprogs \
  sysstat numactl python3.11 perf tmux jq >/dev/null

if ! mountpoint -q $NV; then
  mapfile -t DISKS < <(lsblk -d -n -o NAME,MODEL | awk '/Instance Storage/{print "/dev/"$1}')
  sudo mdadm --create /dev/md0 --run --level=0 --chunk=256 --raid-devices=${#DISKS[@]} "${DISKS[@]}"
  sudo mkfs.xfs -f -q /dev/md0
  sudo mkdir -p $NV && sudo mount -o noatime,nodiratime /dev/md0 $NV
  sudo chown ec2-user:ec2-user $NV
fi

command -v rustup >/dev/null || curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain 1.90
source ~/.cargo/env
rustup toolchain install 1.90 --profile minimal -c rustfmt -c clippy

python3.11 -c 'import sqlite3; sqlite3.connect(":memory:").enable_load_extension(True)'
echo BOOTSTRAP_OK
