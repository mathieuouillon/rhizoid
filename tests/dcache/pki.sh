#!/bin/bash
# Makes the test PKI of the `dcache` CI job (README.md) in the directory
# given, with openssl, thrown away with the runner (no key is committed):
#
#   grid-security/             mounted as the container's /etc/grid-security
#     hostcert.pem, hostkey.pem  the doors' and the pool's certificate, for
#                                localhost and every name and address of
#                                this machine (the pool is reached by one)
#     certificates/              the test authority as grid sites install
#                                it: <hash>.0, .signing_policy, .namespaces
#                                and an empty revocation list <hash>.r0, by
#                                OpenSSL's hash and the one before 1.0
#     vomsdir/                   empty: no VO is trusted (the xrootd door
#                                does not start without it)
#   proxy.pem            RFC 3820 proxy of "rhizoid user", whom gPlazma maps
#   untrusted-proxy.pem  the same name's, from an authority dCache does
#                        not trust
#   unmapped-proxy.pem   "rhizoid stranger"'s, trusted but not mapped
#
# Run from anywhere; the directory must not exist.
set -euo pipefail
out=$1
mkdir "$out"
cd "$out"
w=$(mktemp -d)
trap 'rm -rf "$w"' EXIT
mkdir -p grid-security/certificates grid-security/vomsdir
org="/C=CH/O=rhizoid dcache"

# An authority: $1 its file stem, $2 its name.
authority() {
  openssl req -x509 -newkey rsa:2048 -nodes -keyout "$w/$1.key" -subj "$2" \
    -days 3 -sha256 -out "$w/$1.pem" \
    -addext "basicConstraints=critical,CA:true" \
    -addext "keyUsage=critical,keyCertSign,cRLSign" 2>/dev/null
}

# A certificate: $1 its stem, $2 its name, $3 the issuer's stem, $4 the
# extensions.
issue() {
  openssl req -new -newkey rsa:2048 -nodes -keyout "$w/$1.key" -subj "$2" \
    -out "$w/$1.csr" 2>/dev/null
  printf '%b' "$4" > "$w/$1.ext"
  openssl x509 -req -in "$w/$1.csr" -CA "$w/$3.pem" -CAkey "$w/$3.key" \
    -set_serial "0x$(openssl rand -hex 8)" -days 2 -sha256 \
    -extfile "$w/$1.ext" -out "$w/$1.pem" 2>/dev/null
}

user_ext='basicConstraints=critical,CA:false\nkeyUsage=critical,digitalSignature,keyEncipherment\nextendedKeyUsage=clientAuth\n'

# A proxy of $1's certificate into $2: its name is the user's with a CN
# that is its serial number, as voms-proxy-init makes them.
proxy() {
  local serial=$((RANDOM * 32768 + RANDOM + 1))
  local subject
  subject=$(openssl x509 -in "$w/$1.pem" -noout -subject -nameopt compat | sed 's/^subject=//')
  openssl req -new -newkey rsa:2048 -nodes -keyout "$w/$1-proxy.key" \
    -subj "$subject/CN=$serial" -out "$w/$1-proxy.csr" 2>/dev/null
  printf 'proxyCertInfo=critical,language:id-ppl-inheritAll\nkeyUsage=critical,digitalSignature,keyEncipherment\n' \
    > "$w/$1-proxy.ext"
  openssl x509 -req -in "$w/$1-proxy.csr" -CA "$w/$1.pem" -CAkey "$w/$1.key" \
    -set_serial "$serial" -days 1 -sha256 -extfile "$w/$1-proxy.ext" \
    -out "$w/$1-proxy.pem" 2>/dev/null
  # As voms-proxy-init writes it: the proxy, its key, the user's certificate.
  (umask 077; cat "$w/$1-proxy.pem" "$w/$1-proxy.key" "$w/$1.pem" > "$2")
}

authority ca "$org/CN=rhizoid dcache CA"
authority rogue "/C=CH/O=rhizoid rogue/CN=rhizoid rogue CA"

# The host: every name and address the pool may be given as.
sans="DNS:localhost,IP:127.0.0.1,DNS:$(hostname)"
fqdn=$(hostname -f 2>/dev/null || true)
[ -n "$fqdn" ] && [ "$fqdn" != "$(hostname)" ] && sans="$sans,DNS:$fqdn"
for ip in $(hostname -I 2>/dev/null || true); do
  # IPv4 only: dCache gives the runner's pool an IPv4 address.
  case $ip in *:*) ;; *) sans="$sans,IP:$ip" ;; esac
done
issue host "$org/CN=localhost" ca \
  "basicConstraints=critical,CA:false\nkeyUsage=critical,digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth,clientAuth\nsubjectAltName=$sans\n"
cp "$w/host.pem" grid-security/hostcert.pem
cp "$w/host.key" grid-security/hostkey.pem

issue user "$org/CN=rhizoid user" ca "$user_ext"
issue stranger "$org/CN=rhizoid stranger" ca "$user_ext"
issue intruder "$org/CN=rhizoid user" rogue "$user_ext"
proxy user proxy.pem
proxy stranger unmapped-proxy.pem
proxy intruder untrusted-proxy.pem

# An empty revocation list (dCache requires one: dcache.authn.crl-mode).
mkdir "$w/db"
: > "$w/db/index.txt"
echo 01 > "$w/db/crlnumber"
cat > "$w/ca.cnf" <<CNF
[ca]
default_ca = test
[test]
database = $w/db/index.txt
crlnumber = $w/db/crlnumber
default_md = sha256
default_crl_days = 3
CNF
openssl ca -config "$w/ca.cnf" -gencrl -cert "$w/ca.pem" -keyfile "$w/ca.key" \
  -out "$w/ca.r0" 2>/dev/null

for hash in $(openssl x509 -in "$w/ca.pem" -noout -subject_hash) \
            $(openssl x509 -in "$w/ca.pem" -noout -subject_hash_old); do
  d=grid-security/certificates/$hash
  cp "$w/ca.pem" "$d.0"
  cp "$w/ca.r0" "$d.r0"
  cat > "$d.signing_policy" <<POLICY
access_id_CA   X509   '$org/CN=rhizoid dcache CA'
pos_rights     globus CA:sign
cond_subjects  globus '"$org/*"'
POLICY
  cat > "$d.namespaces" <<NAMESPACES
TO Issuer "$org/CN=rhizoid dcache CA" \\
  PERMIT Subject "$org/.*"
NAMESPACES
done
echo "pki.sh: the test PKI is in $out (host certificate for $sans)"
