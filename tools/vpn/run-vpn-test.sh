#!/bin/bash
# A REAL Android VPN app end to end in the VM rig (docs/svc/net.md "Verification: WireGuard in the VM").
#
#   tools/vpn/run-vpn-test.sh [--fresh-data]
#
# * the WireGuard APK (android/work/vpn/dl/wireguard.apk: download.wireguard.com, sha256 pinned below) runs in the guest with its
#   userspace backend (wireguard-go in libwg-go.so, x86_64);
# * its peer is `tools/vpn/wgpeer` (wireguard-go on a netstack, no TUN, no root, no host interface) listening on 127.0.0.1:PORT of THIS host:
#   the guest reaches it as 10.0.2.2:PORT through qemu's user-mode network (nothing on the host changes);
# * stage 10 (crates/rbinit/src/stage10.rs) drives it and prints `VPNTEST ok|FAIL name: detail`; this script then shows what the PEER saw
#   (`TUNNEL-HTTP ... from 10.99.0.2` = the decrypted request of the guest's app / uid).
set -u
here=$(cd "$(dirname "$0")" && pwd)
proj=$(cd "$here/../.." && pwd)
cd "$proj"
export TMPDIR=$proj/.work/tmp; mkdir -p "$TMPDIR"
W=$proj/android/work/vpn; mkdir -p "$W/w" "$W/out" "$W/dl"
APK=$W/dl/wireguard.apk
WANT_SHA=f92971bc804f4c448e8845ae97e426095eab06ec09a2473a3fa2cfe7288e3298
fresh=(); [ "${1:-}" = --fresh-data ] && fresh=(--fresh-data)

[ -f "$APK" ] || curl -sSL -o "$APK" https://download.wireguard.com/android-client/com.wireguard.android-1.0.20260315.apk
got=$(sha256sum "$APK" | cut -d' ' -f1)
[ "$got" = "$WANT_SHA" ] || { echo "run-vpn-test: $APK has sha256 $got, expected $WANT_SHA"; exit 2; }

# the peer
PEER=$proj/.work/vpn/wgpeer
if [ ! -x "$PEER" ] || [ -n "$(find tools/vpn/wgpeer -newer "$PEER" -type f 2>/dev/null | head -1)" ]; then
	(cd tools/vpn/wgpeer && GOPATH=$proj/.work/go GOFLAGS=-mod=mod GOCACHE=$proj/.work/gocache go build -o "$PEER" .) || exit 2
fi
mapfile -t K1 < <("$PEER" genkey); mapfile -t K2 < <("$PEER" genkey)   # K[0] private, K[1] public
PORT=${VPN_PEER_PORT:-$((20000 + RANDOM % 20000))}
LOG=$W/peer.log; : > "$LOG"
"$PEER" -listen "$PORT" -private "${K1[0]}" -client-public "${K2[1]}" > "$LOG" 2>&1 &
PID=$!
trap 'kill $PID 2>/dev/null' EXIT
for _ in $(seq 1 50); do grep -q PEER-READY "$LOG" && break; sleep 0.1; done
grep -q PEER-READY "$LOG" || { echo "the peer did not start"; cat "$LOG"; exit 2; }

cat > "$W/wg.conf" <<CONF
[Interface]
PrivateKey = ${K2[0]}
Address = 10.99.0.2/32
DNS = 10.99.0.1
MTU = 1280

[Peer]
PublicKey = ${K1[1]}
AllowedIPs = 0.0.0.0/0
Endpoint = 10.0.2.2:$PORT
PersistentKeepalive = 5
CONF

# build the guest binaries now (other workers edit the tree: retry until it builds), then run at once without rebuilding
for i in 1 2 3 4 5 6 7 8 9 10 11 12; do
	out=$(cargo build -q -p rbinit -p rbsm -p rbserver -p rbinstalld -p rbsvc-pm -p rbtap 2>&1) && break
	echo "run-vpn-test: the workspace does not build right now (attempt $i), retrying in 30 s"; echo "$out" | grep -E '^error' -A4 | head -8; sleep 30
done
# ... and the suite APK (tools/android/boot/suite-apk is edited by other workers too)
for i in 1 2 3 4 5 6 7 8 9 10 11 12; do
	tools/android/boot/build-apk.sh "$W/w/apk" suite > "$W/apk-build.log" 2>&1 && break
	echo "run-vpn-test: the suite APK does not build right now (attempt $i), retrying in 30 s"; grep -E "error" -A2 "$W/apk-build.log" | head -6; sleep 30
done
export RB_SKIP_BUILD=1
export RB_NET=1 RB_STAGE_WORK=$W/w RB_OUT_DIR=$W/out RB_EXT_APKS="$APK" RB_EXTRA_ADD="$W/wg.conf:/rbs/wg.conf" RBVM_TIMEOUT=${RBVM_TIMEOUT:-1200}
LOGF=$W/stage10.log
flock "$proj/.work/vm.lock" tools/android/boot/run-stage.sh 10 "${fresh[@]}" -- --zygote-timeout 400 --vpn-conf /rbs/wg.conf --rbserver-arg --bg-allow --rbserver-arg com.wireguard.android \
	--rbserver-env RB_VPN_HOST=routes --rbserver-env RB_VPN_TEST_SCOPE_FILE=/data/local/tmp/vpn-scope --rbserver-env RB_NET_STATE=/data/local/tmp/rbnet-state \
	2>&1 | tee "$LOGF" | grep -E "^(VPNTEST|rbinit: STAGE 10|CHECK|\s+suite:|\s+\[rbserver\]|\s+LOG|\s+startservice|---)" 
rc=${PIPESTATUS[0]}
echo
echo "=== what the PEER saw (decrypted inside wireguard-go's netstack; the guest's tunnel address is 10.99.0.2) ==="
grep -E "TUNNEL-|Received handshake initiation|Sending handshake response|Keypair .* created" "$LOG" | head -40
echo "=== summary ==="
grep -c "^VPNTEST ok" "$LOGF" | sed 's/^/ok checks: /'
grep "^VPNTEST FAIL" "$LOGF" | sed 's/^/FAILED: /'
echo "peer: $(grep -c TUNNEL-HTTP "$LOG") HTTP requests, $(grep -c TUNNEL-DNS "$LOG") DNS queries; full logs: $LOGF $LOG"
exit $rc
