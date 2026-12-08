#!/bin/bash
# How this exchange was recorded (2026-12-08, XRootD 6.2.1 from Homebrew):
# the authority (ca.key, certs/9f4ae3c8.0), the host (host.key, host.pem,
# CN=localhost) and the user were made with OpenSSL 3; the proxy with
#   xrdgsiproxy init -cert user.pem -key user.key -certdir certs \
#     -out proxy.pem -valid 8000:00 -bits 2048
# (the user's key is not kept). Then a gsi-only server, `xrdfs` through
# recproxy.py, and the first gsi message of each side cut out of the
# streams (client-certreq.bin, server-cert.bin).
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
W=$(mktemp -d); mkdir -p "$W/data" "$W/rec"; echo hello > "$W/data/hello"
cat > "$W/xrootd.cfg" <<C
xrd.port 21094
all.export /
oss.localroot $W/data
xrootd.seclib libXrdSec.so
sec.protocol gsi -certdir:$HERE/certs -cert:$HERE/host.pem -key:$HERE/host.key -gmapopt:0 -crl:0 -dlgpxy:0 -vomsat:0
sec.protbind * only gsi
C
xrootd -c "$W/xrootd.cfg" -l "$W/xrootd.log" -n rec &
SERVER=$!
python3 "$HERE/recproxy.py" 21095 21094 "$W/rec" &
PROXY=$!
sleep 2
cp "$HERE/proxy.pem" "$W/proxy.pem"; chmod 600 "$W/proxy.pem"
X509_USER_PROXY=$W/proxy.pem X509_CERT_DIR=$HERE/certs XrdSecPROTOCOL=gsi \
  xrdfs root://localhost:21095 stat /hello
kill $PROXY $SERVER
echo "streams in $W/rec (1.c2s, 1.s2c); time $(date +%s)"
