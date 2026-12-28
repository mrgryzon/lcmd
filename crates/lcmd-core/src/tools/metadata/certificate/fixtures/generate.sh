#!/bin/sh
# Regenerates the certificate fixtures of the metadata tests with OpenSSL 3.4
# or newer (for -not_before/-not_after). The private keys are throwaway: they
# are made in a temporary folder and deleted, except where a fixture is a key
# container on purpose (the PKCS#12 files and the encrypted keys, all with the
# password "test"). Run from anywhere: ./generate.sh
set -eu
out=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"

# Root CA: EC P-256, self-signed, 2020-01-01 to 2120-01-01.
openssl ecparam -name prime256v1 -genkey -noout -out ca.key
openssl req -x509 -new -key ca.key -sha256 -subj "/C=PL/O=lcmd tests/CN=lcmd Test Root CA" \
  -not_before 20200101000000Z -not_after 21200101000000Z -set_serial 0x01 \
  -addext "basicConstraints=critical,CA:TRUE,pathlen:1" \
  -addext "keyUsage=critical,keyCertSign,cRLSign" \
  -addext "subjectKeyIdentifier=hash" -out ca.crt

sign() { # name days-from days-until extensions-file key-args
  openssl x509 -req -in "$1.csr" -CA ca.crt -CAkey ca.key -sha256 \
    -not_before "$2" -not_after "$3" -set_serial "$4" -extfile "$1.ext" -out "$1.crt"
}

# Leaf: RSA 2048, 2025-01-01 to 2125-01-01, eight alternative names.
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out leaf.key
openssl req -new -key leaf.key -subj "/C=PL/ST=Mazovia/L=Warsaw/O=Example Org/OU=Web/CN=www.example.test" -out leaf.csr
cat > leaf.ext <<'X'
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature,keyEncipherment
extendedKeyUsage=serverAuth,clientAuth
subjectAltName=DNS:www.example.test,DNS:example.test,IP:192.0.2.1,email:admin@example.test,URI:https://example.test/,DNS:a.example.test,DNS:b.example.test,DNS:c.example.test
X
sign leaf 20250101000000Z 21250101000000Z 0x1000a1b2c3

# Expired: Ed25519, 2000-01-01 to 2001-01-01.
openssl genpkey -algorithm ED25519 -out expired.key
openssl req -new -key expired.key -subj "/O=Example Org/CN=expired.example.test" -out expired.csr
printf 'basicConstraints=CA:FALSE\nsubjectAltName=DNS:expired.example.test\n' > expired.ext
sign expired 20000101000000Z 20010101000000Z 0x02

# Not valid yet: EC P-384, 2100-01-01 to 2101-01-01.
openssl ecparam -name secp384r1 -genkey -noout -out future.key
openssl req -new -key future.key -subj "/CN=future.example.test" -out future.csr
printf 'basicConstraints=CA:FALSE\n' > future.ext
sign future 21000101000000Z 21010101000000Z 0x03

cp ca.crt leaf.crt expired.crt future.crt "$out/"
cat leaf.crt ca.crt > "$out/chain.pem"
openssl x509 -in leaf.crt -outform DER -out "$out/leaf.der"
openssl crl2pkcs7 -nocrl -certfile "$out/chain.pem" -outform DER -out "$out/chain.p7b"
openssl crl2pkcs7 -nocrl -certfile "$out/chain.pem" -out "$out/chain-pem.p7b"

# A request with an alternative name.
openssl req -new -key leaf.key -subj "/O=Example Org/CN=csr.example.test" \
  -addext "subjectAltName=DNS:csr.example.test" -out "$out/request.csr"

# A CRL of the root CA that revokes the expired certificate.
mkdir ca && : > ca/index.txt && echo 1000 > ca/crlnumber
cat > ca.cnf <<'X'
[ca]
default_ca = test
[test]
database = ca/index.txt
crlnumber = ca/crlnumber
default_md = sha256
default_crl_days = 30
X
openssl ca -config ca.cnf -keyfile ca.key -cert ca.crt -revoke expired.crt
openssl ca -config ca.cnf -keyfile ca.key -cert ca.crt -gencrl -out "$out/revoked.crl"

# Public key and encrypted private keys (password "test").
openssl pkey -in leaf.key -pubout -out "$out/public-key.pem"
openssl pkey -in future.key -aes256 -passout pass:test -out "$out/encrypted-key.pem"
openssl rsa -in leaf.key -traditional -aes128 -passout pass:test -out "$out/legacy-encrypted-key.pem"

# PKCS#12: certificates in the clear and the key shrouded, then everything
# encrypted (the OpenSSL defaults).
openssl pkcs12 -export -inkey leaf.key -in leaf.crt -certfile ca.crt -name "Example leaf" \
  -certpbe NONE -passout pass:test -out "$out/clear-certs.p12"
openssl pkcs12 -export -inkey leaf.key -in leaf.crt -certfile ca.crt -name "Example leaf" \
  -passout pass:test -out "$out/encrypted.p12"
