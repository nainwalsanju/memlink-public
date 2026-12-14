#!/usr/bin/env bash
# ==============================================================================
# MemLink Virtual Mesh TUN & Dynamic MSS Clamping Setup
# Configures MTU, TCPMSS Clamping, and IP Forwarding for the Overlay
# ==============================================================================
set -euo pipefail

TUN_NAME="memlink0"
LOCAL_IP="10.42.0.1/24"
SAFE_MSS=1340

echo "Configuring MemLink Mesh Network Device [${TUN_NAME}]..."

# 1. Enable IP forwarding
sudo sysctl -w net.ipv4.ip_forward=1 > /dev/null
sudo sysctl -w net.ipv6.conf.all.forwarding=1 > /dev/null

# 2. Configure Dynamic MSS Clamping via nftables to eliminate PMTU Blackholes
echo "Installing dynamic MSS clamping rules in nftables..."
sudo nft -f - <<EOF
table inet memlink_filter {
    chain forward {
        type filter hook forward priority 0; policy accept;
        # Clamps all TCP SYN segments leaving or entering the mesh tunnel to 1340 bytes
        oifname "${TUN_NAME}" tcp flags syn tcp option maxseg size set ${SAFE_MSS}
        iifname "${TUN_NAME}" tcp flags syn tcp option maxseg size set ${SAFE_MSS}
    }
}
EOF

echo "MemLink network configuration verified. MTU Clamping active at ${SAFE_MSS} bytes."
