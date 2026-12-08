#!/bin/bash
# Makes the certificates and revocation lists of tests/data/gsi/checks
# with OpenSSL 3, under the authority of the recorded exchange (rhizoid
# real CA, 9f4ae3c8, in ../xrootd-6.2.1). Run from this directory:
#   ./make.sh
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
R=$HERE/../xrootd-6.2.1; OUT=$HERE; W=$(mktemp -d); cd $W
mkdir -p $OUT
cat > x.cnf <<'C'
[ ca ]
default_ca = ca_
[ ca_ ]
dir = .
database = ./index.txt
new_certs_dir = ./new
serial = ./serial
default_md = sha256
policy = any
unique_subject = no
copy_extensions = none
default_crl_days = 3650
[ any ]
countryName = optional
organizationName = optional
commonName = supplied
[ req ]
distinguished_name = dn
prompt = no
[ dn ]
CN = x
[ ca_ext ]
basicConstraints = critical,CA:true
keyUsage = critical,keyCertSign,cRLSign
[ ca_nocrl ]
basicConstraints = critical,CA:true
keyUsage = critical,keyCertSign
[ host ]
basicConstraints = CA:false
keyUsage = critical,digitalSignature,keyEncipherment
extendedKeyUsage = serverAuth
subjectAltName = DNS:localhost
[ host_critical ]
basicConstraints = CA:false
keyUsage = critical,digitalSignature,keyEncipherment
subjectAltName = DNS:localhost
1.2.3.4 = critical,DER:0500
[ host_ip ]
basicConstraints = CA:false
subjectAltName = IP:127.0.0.1
[ host_client ]
basicConstraints = CA:false
extendedKeyUsage = clientAuth
subjectAltName = DNS:localhost
[ host_encipher ]
basicConstraints = CA:false
keyUsage = critical,keyEncipherment
subjectAltName = DNS:localhost
[ crl_delta ]
2.5.29.27 = critical,DER:020101
C
mkdir new; touch index.txt; echo 1000 > serial
key() { openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:${2:-2048} -out $1 2>/dev/null; }
# A self-signed authority: name, key, out, ext.
root() { openssl req -new -x509 -config x.cnf -key $2 -subj "$1" -days 3650 -sha256 -extensions ${4:-ca_ext} -out $3; }
# A certificate signed through `openssl ca`: subject, key, issuer cert, issuer key, ext, out, [md].
sign() {
  openssl req -new -config x.cnf -key $2 -subj "$1" -out req.csr
  openssl ca -batch -config x.cnf -cert $3 -keyfile $4 -extensions $5 -extfile x.cnf -md ${7:-sha256} -days 3650 -notext -in req.csr -out $6 2>/dev/null
}
cp $R/certs/9f4ae3c8.0 root.pem; cp $R/ca.key root.key
cp root.pem $OUT/root.pem
key host.key
sign "/C=CH/O=rhizoid real/CN=localhost" host.key root.pem root.key host $OUT/leaf.pem
sign "/C=CH/O=rhizoid real/CN=localhost" host.key root.pem root.key host $OUT/sha1.pem sha1
sign "/C=CH/O=rhizoid real/CN=localhost" host.key root.pem root.key host_critical $OUT/critical.pem
sign "/C=CH/O=rhizoid real/CN=127.0.0.1 server" host.key root.pem root.key host_ip $OUT/ip.pem
sign "/C=CH/O=rhizoid real/CN=localhost" host.key root.pem root.key host_client $OUT/client.pem
sign "/C=CH/O=rhizoid real/CN=localhost" host.key root.pem root.key host_encipher $OUT/encipher.pem
openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out ec.key 2>/dev/null
sign "/C=CH/O=rhizoid real/CN=localhost" ec.key root.pem root.key host $OUT/ec.pem
# An authority of the same name as the root, another RSA key; one with an EC key.
key rogue.key; root "/C=CH/O=rhizoid real/CN=rhizoid real CA" rogue.key $OUT/rogue.pem
root "/C=CH/O=rhizoid real/CN=rhizoid real CA" ec.key $OUT/ec-root.pem
# A 1024-bit authority, and a host under it.
key weak.key 1024; root "/C=CH/O=rhizoid real/CN=rhizoid weak CA" weak.key $OUT/weak-root.pem
sign "/C=CH/O=rhizoid real/CN=localhost" host.key $OUT/weak-root.pem weak.key host $OUT/weak-leaf.pem
# An intermediate, and a host under it.
key sub.key
sign "/C=CH/O=rhizoid real/CN=rhizoid real sub CA" sub.key root.pem root.key ca_ext $OUT/sub.pem
sign "/C=CH/O=rhizoid real/CN=localhost" host.key $OUT/sub.pem sub.key host $OUT/sub-leaf.pem
# Eight intermediates: one too many.
prev=root.pem; prevkey=root.key
for i in 1 2 3 4 5 6 7 8; do
  sign "/C=CH/O=rhizoid real/CN=rhizoid deep CA $i" sub.key $prev $prevkey ca_ext $OUT/deep$i.pem
  prev=$OUT/deep$i.pem; prevkey=sub.key
done
sign "/C=CH/O=rhizoid real/CN=localhost" host.key $prev $prevkey host $OUT/deep-leaf.pem
# An authority that may not sign lists, and a host under it.
key nocrl.key; root "/C=CH/O=rhizoid real/CN=rhizoid no CRL CA" nocrl.key $OUT/nocrl-root.pem ca_nocrl
sign "/C=CH/O=rhizoid real/CN=localhost" host.key $OUT/nocrl-root.pem nocrl.key host $OUT/nocrl-leaf.pem

# Revocation lists of the root. Index entries are the root's certificates.
gencrl() { openssl ca -batch -config x.cnf -cert ${3:-root.pem} -keyfile ${4:-root.key} -gencrl $1 -out $2 2>/dev/null; }
gencrl "" $OUT/crl-none.pem
openssl crl -in $OUT/crl-none.pem -outform DER -out $OUT/crl-none.der
gencrl "-crlhours 1" $OUT/crl-expired.pem
gencrl "-crlexts crl_delta" $OUT/crl-delta.pem
cp index.txt index.keep
openssl ca -batch -config x.cnf -cert root.pem -keyfile root.key -revoke $OUT/leaf.pem 2>/dev/null
gencrl "" $OUT/crl-leaf.pem
openssl crl -in $OUT/crl-leaf.pem -outform DER -out $OUT/crl-leaf.der
cp index.keep index.txt
openssl ca -batch -config x.cnf -cert root.pem -keyfile root.key -revoke $OUT/sub.pem 2>/dev/null
gencrl "" $OUT/crl-sub.pem
cp index.keep index.txt
gencrl "" $OUT/crl-rogue.pem $OUT/rogue.pem rogue.key
gencrl "" $OUT/crl-nocrl.pem $OUT/nocrl-root.pem nocrl.key
for f in $OUT/*.pem; do case $f in *crl*) ;; *) openssl x509 -in $f -noout -hash -subject | paste - - ;; esac; done
rm -rf $W
