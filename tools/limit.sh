#!/bin/sh
# Runs a command on a few CPUs and with a memory limit, so that the machine stays usable:
#
#   tools/limit.sh python3 tools/datalog-alloy/check.py
#   LIMIT_CPUS=2 LIMIT_MEM=4G make test-ephyra
#   LIMIT_CPUS=all LIMIT_MEM=infinity make test-ephyra    # no limits
#
# If it needs more memory, the system stops it. Without systemd there is only the limit on
# CPUs. In CI there is none, since nobody else uses that machine.
set -eu

if [ -n "${CI:-}" ] || [ -n "${LIMITED:-}" ]; then
    exec "$@"
fi
export LIMITED=1
cpus=${LIMIT_CPUS:-6}
mem=${LIMIT_MEM:-8G}

# Programs see how many CPUs they have this way, and start as many threads.
all=$(nproc --all 2>/dev/null || echo 1)
if [ "$cpus" != all ] && [ "$cpus" -lt "$all" ] && command -v taskset >/dev/null; then
    # From the middle: often the first ones are the fast ones, and the last ones very slow.
    first=$(((all - cpus + 2) / 2))
    set -- taskset -c "$first-$((first + cpus - 1))" "$@"
fi
if [ "$cpus" != all ]; then
    set -- nice -n 10 "$@"
fi
if [ "$mem" != infinity ]; then
    if systemd-run --user --scope -q true 2>/dev/null; then
        set -- systemd-run --user --scope -q -p "MemoryMax=$mem" -p MemorySwapMax=0 "$@"
    else
        echo "limit.sh: no systemd here, so memory isn't limited" >&2
    fi
fi
exec "$@"
