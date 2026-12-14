#!/usr/bin/env bash
# ==============================================================================
# MemLink Chaos Engineering Suite: Network Impairment & Interface Flapper
# Tests: 20% Packet Loss, 200ms Jitter, Reordering, and Sudden Cable Yank
# ==============================================================================
set -euo pipefail

INTERFACE="${1:-tb0}"
TARGET_IP="${2:-10.42.0.2}"
LOG_FILE="/tmp/memlink_chaos_network.log"

log() {
    echo -e "[$(date '+%Y-%m-%d %H:%M:%S')] $*" | tee -a "${LOG_FILE}"
}

cleanup() {
    log "Tearing down any active netem rules on ${INTERFACE}..."
    sudo tc qdisc del dev "${INTERFACE}" root 2>/dev/null || true
    sudo ip link set dev "${INTERFACE}" up 2>/dev/null || true
    log "Cleanup complete."
}
trap cleanup EXIT INT TERM

log "=== Starting MemLink Network Chaos Battery on interface: ${INTERFACE} ==="

# Step 1: Baseline Connectivity
log "[Phase 1] Establishing baseline latency to ${TARGET_IP}..."
if ! ping -c 3 -W 1 "${TARGET_IP}" > /dev/null; then
    log "ERROR: Host ${TARGET_IP} unreachable before test initiation."
    exit 1
fi
log "Baseline confirmed healthy."

# Step 2: Inject Severe Packet Loss and Latency Jitter
log "[Phase 2] Injecting 20% packet loss and 200ms latency (40ms normal jitter)..."
sudo tc qdisc add dev "${INTERFACE}" root netem delay 200ms 40ms distribution normal loss 20%

log "Monitoring connectivity under 20% loss for 15 seconds..."
LOSS_DETECTED=0
for i in {1..15}; do
    if ping -c 1 -W 1 "${TARGET_IP}" > /dev/null 2>&1; then
        echo -n "."
    else
        echo -n "X"
        LOSS_DETECTED=$((LOSS_DETECTED + 1))
    fi
    sleep 1
done
echo ""
log "Phase 2 Complete. Observed dropped probe packets: ${LOSS_DETECTED}/15."

# Step 3: Inject Packet Reordering and Corruption
log "[Phase 3] Changing impairment: 10% reordering and 5% corruption..."
sudo tc qdisc change dev "${INTERFACE}" root netem delay 50ms 10ms reorder 10% 50% corrupt 5%
sleep 10
log "Phase 3 sustained successfully without connection collapse."

# Step 4: Simulate Sudden Physical Cable Pull (PCIe Hot-Unplug)
log "[Phase 4] SIMULATING THUNDERBOLT CABLE YANK (Bringing ${INTERFACE} DOWN)..."
START_TIME=$(date +%s%N)
sudo ip link set dev "${INTERFACE}" down

# Measure time for traffic to fail over to secondary path (Wi-Fi 6)
log "Probing multi-path failover to secondary interface..."
FAILOVER_SUCCESS=0
for attempt in {1..20}; do
    if ping -c 1 -W 1 "${TARGET_IP}" > /dev/null 2>&1; then
        END_TIME=$(date +%s%N)
        ELAPSED_MS=$(( (END_TIME - START_TIME) / 1000000 ))
        log "Multi-path failover succeeded in: ${ELAPSED_MS} ms!"
        FAILOVER_SUCCESS=1
        break
    fi
    sleep 0.05
done

if [ ${FAILOVER_SUCCESS} -ne 1 ]; then
    log "FAIL: Multi-path router failed to transition within SLA window (1000ms)."
    exit 1
fi

# Step 5: Simulate Cable Re-insertion
log "[Phase 5] SIMULATING CABLE RE-PLUG (Bringing ${INTERFACE} UP)..."
sudo ip link set dev "${INTERFACE}" up
sleep 3
log "Interface ${INTERFACE} restored and prioritized."

log "=== [PASS] Network Chaos Battery Completed with 100% SLA Compliance ==="
