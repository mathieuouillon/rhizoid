#!/bin/bash
# Signed requests (kXR_sigver), proxy delegation (kXGS_pxyreq) and a login
# by certificate and key against a real XRootD from Homebrew, 6.2.1 or
# newer: first run by hand on 2026-12-08 (macOS, OpenSSL 3.4, XRootD
# 6.2.1), now weekly in CI (.github/workflows/xrootd-gsi.yml). A gsi-only
# server at each signing level, the client asking to delegate
# (`kOptsDlgPxy`: XRootD 6.2.1 and 6.2.2 drop the server's own
# `-dlgpxy:request` as they read their configuration, XrdSecProtocolgsi.cc
# line 2742 in 6.2.1, 2753 in 6.2.2) and the server exporting the proxy to
# a file, and `a_real_gsi_server_serves_every_fixture` reading every
# fixture and writing a file through it. At `pedantic` every request is
# signed, reads too, so the server checks each one.
#
# The user (of the test authority here, its key thrown away after) gets a
# proxy that may sign one more (`-path-length 1`): xrdgsiproxy's default,
# 0, may not (RFC 3820), and the login would fail.
#
# Run from anywhere; XROOTD_BIN names XRootD's bin directory (default:
# Homebrew's), CARGO a wrapper (default: cargo). On failure the servers'
# logs are printed.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
CRATE=$(cd "$HERE/../../../.." && pwd)
X=${XROOTD_BIN:-/opt/homebrew/opt/xrootd/bin}
CARGO=${CARGO:-cargo}
# 6.2.1 is the oldest XRootD this was run against.
V=$({ "$X/xrootd" -v 2>&1 || true; } | sed -n 's/^v\([0-9][0-9.]*\).*/\1/p' | head -n 1)
if [ -z "$V" ] || [ "$(printf '6.2.1\n%s\n' "$V" | sort -t. -k1,1n -k2,2n -k3,3n | head -n 1)" != 6.2.1 ]; then
  echo "signed.sh: needs XRootD 6.2.1 or newer, found '${V:-no version}' in $X; set XROOTD_BIN" >&2
  exit 1
fi
echo "XRootD $V from $X"
W=$(mktemp -d)
SERVER=
# The server stopped and the keys gone, however the script ends; on a
# failure, the servers' logs.
finish() {
  local status=$?
  [ -n "$SERVER" ] && kill "$SERVER" 2>/dev/null
  rm -f "$W/user.key" "$W/proxy.pem" "$W/host.key"
  if [ "$status" -ne 0 ]; then
    for log in "$W"/signed/xrootd-*.log; do
      [ -f "$log" ] && { echo "== $log"; tail -n 200 "$log"; }
    done
  fi
  exit "$status"
}
trap finish EXIT
mkdir -p "$W/data/out" "$W/dlg"
# The host key as XRootD takes it: readable by its owner alone (git keeps
# it 644).
cp "$HERE/host.key" "$W/host.key"; chmod 600 "$W/host.key"
for f in uproot_trees uproot_hists uproot_rntuple root_tree root_codecs; do
  cp "$CRATE/tests/data/$f.root" "$W/data/"
done

openssl req -new -newkey rsa:2048 -nodes -keyout "$W/user.key" \
  -subj "/C=CH/O=rhizoid real/CN=Real User" -out "$W/user.csr" 2>/dev/null
printf 'keyUsage=critical,digitalSignature,keyEncipherment\nbasicConstraints=CA:false\n' \
  > "$W/user.ext"
openssl x509 -req -in "$W/user.csr" -CA "$HERE/certs/9f4ae3c8.0" -CAkey "$HERE/ca.key" \
  -days 2 -extfile "$W/user.ext" -out "$W/user.pem" 2>/dev/null
chmod 600 "$W/user.key"
"$X/xrdgsiproxy" init -cert "$W/user.pem" -key "$W/user.key" -certdir "$HERE/certs" \
  -out "$W/proxy.pem" -valid 2:00 -bits 2048 -path-length 1

# Starts a server that requires `sec.level all $1`, runs the test with the
# environment given after it, stops the server.
run() {
  local level=$1; shift
  cat > "$W/xrootd.cfg" <<C
xrd.port 21096
all.export /
oss.localroot $W/data
xrootd.seclib libXrdSec.so
sec.protocol gsi -certdir:$HERE/certs -cert:$HERE/host.pem -key:$W/host.key -gmapopt:0 -crl:0 -vomsat:0 -dlgpxy:request -exppxy:$W/dlg/x509up_<user>
sec.protbind * only gsi
sec.level all $level
C
  rm -f "$W"/dlg/*
  "$X/xrootd" -c "$W/xrootd.cfg" -l "$W/xrootd-$level.log" -n signed &
  SERVER=$!
  for _ in $(seq 50); do nc -z localhost 21096 2>/dev/null && break; sleep 0.2; done
  env X509_USER_PROXY="$W/proxy.pem" X509_CERT_DIR="$HERE/certs" \
    RHIZOID_GSI_SERVER=root://localhost:21096//  RHIZOID_GSI_WRITABLE=root://localhost:21096//out \
    "$@" $CARGO test -p rhizoid-io --all-features --test xrootd \
    -- --exact a_real_gsi_server_serves_every_fixture 2>&1 | tee "$W/test.log"
  # The test returns at once without RHIZOID_GSI_SERVER, and a filter that
  # matches nothing passes: it must have run.
  grep -q "test result: ok. 1 passed" "$W/test.log" ||
    { echo "signed.sh: the test did not run at sec.level $level" >&2; exit 1; }
  kill $SERVER
  wait $SERVER 2>/dev/null || true
  SERVER=
}

for level in compatible standard intense pedantic; do
  run $level RHIZOID_GSI_DELEGATE=1
  # The server holds the delegated proxy.
  openssl x509 -in "$W/dlg"/x509up_* -noout -subject -issuer -ext proxyCertInfo
done
run pedantic RHIZOID_GSI_CERT="$W/user.pem" RHIZOID_GSI_KEY="$W/user.key"
# No signature refused (a refusal would also fail the test).
ls "$W"/signed/xrootd-*.log > /dev/null
if grep -h "verification failed" "$W"/signed/xrootd-*.log; then
  echo "signed.sh: the server refused a signature" >&2
  exit 1
fi
echo "logs in $W/signed"
