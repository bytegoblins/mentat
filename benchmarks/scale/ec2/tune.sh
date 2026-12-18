#!/usr/bin/env bash
# Kernel tuning for the scale run (written for r6id.metal: 128 vCPU,
# 2 sockets, 1 TiB RAM). Run after ec2/bootstrap.sh.
#   bash ec2/tune.sh
#
# Reasoning, recorded here so env.txt can point at it:
#   THP never, governor performance (where the metal box exposes cpufreq),
#     numa_balancing 0: steadier latencies across runs.
#   swappiness 1, dirty_background_bytes 1 GiB / dirty_bytes 4 GiB: writeback
#     starts early and in bounded bursts, so a bulk load does not stall
#     readers behind one huge flush.
set -euxo pipefail

echo never | sudo tee /sys/kernel/mm/transparent_hugepage/enabled /sys/kernel/mm/transparent_hugepage/defrag >/dev/null
sudo sysctl -q -w kernel.numa_balancing=0 vm.overcommit_memory=0 vm.swappiness=1 \
  vm.dirty_background_bytes=1073741824 vm.dirty_bytes=4294967296
for g in /sys/devices/system/cpu/cpu*/cpufreq/scaling_governor; do echo performance | sudo tee "$g" >/dev/null 2>&1 || true; done
echo TUNE_OK
