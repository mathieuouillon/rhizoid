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
  if [ -n "$SERVER" ]; then kill "$SERVER" 2>/dev/null || true; fi
  rm -f "$W/user.key" "$W/proxy.pem" "$W/host.key"
  if [ "$status" -ne 0 ]; then
    for log in "$W"/signed/xrootd-*.log; do
      if [ -f "$log" ]; then echo "== $log"; tail -n 200 "$log"; fi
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

# Starts a server that requires `sec.level all $2` and logs to
# signed/xrootd-$1.log, runs the test with the environment given after
# (arguments of `env`), stops the server.
run() {
  local name=$1 level=$2; shift 2
  cat > "$W/xrootd.cfg" <<C
xrd.port 21096
all.export /
oss.localroot $W/data
xrootd.seclib libXrdSec.so
sec.protocol gsi -certdir:$HERE/certs -cert:$HERE/host.pem -key:$W/host.key -gmapopt:0 -crl:0 -vomsat:0 -dlgpxy:request -exppxy:$W/dlg/x509up_<user>
sec.protbind * only gsi
sec.level all $level
C
  # Nothing left by the run before: the proxy it delegated, the file it
  # wrote (the same bytes each time).
  rm -f "$W"/dlg/* "$W"/data/out/*
  if nc -z localhost 21096 2>/dev/null; then
    echo "signed.sh: port 21096 is already taken" >&2; exit 1
  fi
  "$X/xrootd" -c "$W/xrootd.cfg" -l "$W/xrootd-$name.log" -n signed &
  SERVER=$!
  for _ in $(seq 50); do
    nc -z localhost 21096 2>/dev/null && break
    kill -0 "$SERVER" 2>/dev/null || { echo "signed.sh: xrootd stopped at start" >&2; exit 1; }
    sleep 0.2
  done
  nc -z localhost 21096 2>/dev/null ||
    { echo "signed.sh: xrootd did not listen within 10 s" >&2; exit 1; }
  env "$@" X509_CERT_DIR="$HERE/certs" \
    RHIZOID_GSI_SERVER=root://localhost:21096//  RHIZOID_GSI_WRITABLE=root://localhost:21096//out \
    $CARGO test -p rhizoid-io --all-features --test xrootd \
    -- --exact --nocapture a_real_gsi_server_serves_every_fixture 2>&1 | tee "$W/test.log"
  # A filter that matches nothing passes, and so does the test when it
  # finds no server to log in to: it must have run, and logged in.
  if ! grep -q "test result: ok. 1 passed" "$W/test.log" ||
    grep -q "RHIZOID_GSI_SERVER is not set" "$W/test.log"; then
    echo "signed.sh: the test did not run against the server ($name)" >&2; exit 1
  fi
  # The server requires the signing level of its configuration.
  grep -q "Remote protection level: $level" "$W/signed/xrootd-$name.log" ||
    { echo "signed.sh: the server's log shows no 'Remote protection level: $level' ($name)" >&2; exit 1; }
  kill "$SERVER"
  wait "$SERVER" 2>/dev/null || true
  SERVER=
}

for level in compatible standard intense pedantic; do
  run "$level" "$level" X509_USER_PROXY="$W/proxy.pem" RHIZOID_GSI_DELEGATE=1
  # The server holds a proxy of the user's proxy, delegated.
  openssl x509 -in "$W/dlg"/x509up_* -noout -subject -issuer -ext proxyCertInfo
  [ "$(openssl x509 -in "$W/dlg"/x509up_* -noout -issuer | sed 's/^issuer= *//')" = \
    "$(openssl x509 -in "$W/proxy.pem" -noout -subject | sed 's/^subject= *//')" ] ||
    { echo "signed.sh: the delegated proxy is not signed by the user's proxy ($level)" >&2; exit 1; }
done
# By certificate and key alone: no proxy in the environment, none delegated.
run cert-and-key pedantic -u X509_USER_PROXY \
  RHIZOID_GSI_CERT="$W/user.pem" RHIZOID_GSI_KEY="$W/user.key"
if ls "$W"/dlg/x509up_* > /dev/null 2>&1; then
  echo "signed.sh: a proxy was delegated on the certificate-and-key login" >&2; exit 1
fi
# No signature refused (a refusal would also fail the test).
ls "$W"/signed/xrootd-*.log > /dev/null
if grep -h "verification failed" "$W"/signed/xrootd-*.log; then
  echo "signed.sh: the server refused a signature" >&2
  exit 1
fi
echo "logs in $W/signed"
