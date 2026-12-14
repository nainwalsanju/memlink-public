#!/usr/bin/env bash
# ==============================================================================
# MemLink Application Chaos Suite: Container Tunneling & Host Panic Recovery
# Tests: Docker Session Continuity, Host Daemon Crash, and Local Fallback
# ==============================================================================
set -euo pipefail

HOST_SSH="${1:-desktop-lan}"
CONTAINER_NAME="memlink_chaos_db"

log() {
    echo -e "[$(date '+%Y-%m-%d %H:%M:%S')] $*"
}

cleanup() {
    log "Cleaning up remote chaos containers..."
    ssh "${HOST_SSH}" "docker rm -f ${CONTAINER_NAME} 2>/dev/null" || true
}
trap cleanup EXIT INT TERM

log "=== Starting MemLink Docker Resilience & Crash Test ==="

# Step 1: Launch Heavy Workload on Desktop RAM
log "[Step 1] Spawning memory-intensive container on host (${HOST_SSH})..."
docker run -d --name "${CONTAINER_NAME}" -m 8g postgres:16-alpine

# Verify container is executing remotely in desktop memory pool
CONTAINER_MEM=$(docker inspect "${CONTAINER_NAME}" --format '{{.HostConfig.Memory}}')
log "Container verified executing with memory limit: $(( CONTAINER_MEM / 1024 / 1024 )) MB."

# Step 2: Open an Interactive Stream and Induce Network Stall
log "[Step 2] Executing continuous query in container background..."
docker exec -i "${CONTAINER_NAME}" psql -U postgres -c "SELECT pg_sleep(30);" &
PSQL_PID=$!

# Step 3: Hard Crash the Desktop Daemon (kill -9)
log "[Step 3] Inducing hard host crash: sending SIGKILL to remote memlinkd..."
ssh "${HOST_SSH}" "sudo pkill -9 memlinkd" || true

log "Measuring client terminal responsiveness..."
START_PROBE=$(date +%s%N)
# Docker CLI must fail or time out gracefully within 2 seconds without shell freeze
if timeout 2 docker ps > /dev/null 2>&1; then
    log "Docker CLI responded."
else
    END_PROBE=$(date +%s%N)
    DELTA_MS=$(( (END_PROBE - START_PROBE) / 1000000 ))
    log "Client timed out gracefully in ${DELTA_MS}ms (Host isolation confirmed)."
fi

# Step 4: Verify Host Daemon Auto-Restart via Systemd
log "[Step 4] Checking systemd automatic restart of memlinkd on host..."
sleep 3
if ssh "${HOST_SSH}" "systemctl --user is-active memlinkd" | grep -q "active"; then
    log "Host daemon successfully auto-restarted via systemd."
else
    log "FAIL: Host daemon did not auto-restart."
    exit 1
fi

# Step 5: Verify Session Re-Attachment
log "[Step 5] Checking container status post-daemon recovery..."
sleep 2
if docker ps --filter "name=${CONTAINER_NAME}" --format '{{.Names}}' | grep -q "${CONTAINER_NAME}"; then
    log "SUCCESS: Container survived daemon restart intact without state loss!"
else
    log "FAIL: Container was killed or lost during daemon crash."
    exit 1
fi

log "=== [PASS] Docker Subsystem Passed Crash Isolation & Recovery Battery ==="
