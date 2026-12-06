#!/bin/sh
# t8-dev-tls.sh [ip ...] — Task 8 of spike 2: a local certificate authority (CA) for development and a server
# certificate for this Mac's LAN addresses and its .local host name. Uses openssl (a real ferrobase would do the same
# in Rust with the rcgen crate and serve it with rustls).
#
# Output in spike/dev-tls/ (git-ignored; the CA's private key is NEVER committed):
#   ca.key, ca.pem          the CA (made once; kept when it exists, so a phone that trusts it keeps trusting it)
#   ca.cer                  the CA in DER form: the file that a phone installs
#   server.key, server.pem  the server certificate (made again on each run: the LAN address can change)
#   server.sans             the names in the server certificate, one per line
# Nothing is added to this Mac's trust store.
#
# The server certificate follows Apple's rules for a TLS server certificate (iOS 13 and later):
# RSA 2048, SHA-256, subjectAltName with every name, extendedKeyUsage serverAuth, validity <= 825 days (397 here).
set -e
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
D="$ROOT/dev-tls"
mkdir -p "$D/public"
chmod 700 "$D"
HOST="$(scutil --get LocalHostName).local"
if [ $# -gt 0 ]; then IPS="$*"; else
    IPS=$(ifconfig | awk '/inet / && $2 != "127.0.0.1" && $2 !~ /^169\.254\./ {print $2}')
fi

if [ ! -f "$D/ca.key" ]; then
    openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:3072 -out "$D/ca.key" 2>/dev/null
    chmod 600 "$D/ca.key"
    cat > "$D/ca.cnf" <<EOF
[req]
distinguished_name = dn
prompt = no
x509_extensions = v3
[dn]
CN = Ferrobase spike dev CA ($(scutil --get LocalHostName))
O = Ferrobase spike (development only)
[v3]
basicConstraints = critical, CA:TRUE, pathlen:0
keyUsage = critical, keyCertSign, cRLSign
subjectKeyIdentifier = hash
EOF
    openssl req -x509 -new -key "$D/ca.key" -sha256 -days 3650 -config "$D/ca.cnf" -out "$D/ca.pem"
    echo "made a new CA: $D/ca.pem (a phone that trusted an older CA must install this one)"
fi
openssl x509 -in "$D/ca.pem" -outform DER -out "$D/ca.cer"
cp "$D/ca.cer" "$D/public/ferrobase-dev-ca.cer"
cp "$D/ca.pem" "$D/public/ferrobase-dev-ca.pem"

SAN="DNS:$HOST,DNS:localhost,IP:127.0.0.1"
for ip in $IPS; do SAN="$SAN,IP:$ip"; done
cat > "$D/server.cnf" <<EOF
[req]
distinguished_name = dn
prompt = no
[dn]
CN = $HOST
[v3]
basicConstraints = critical, CA:FALSE
keyUsage = critical, digitalSignature, keyEncipherment
extendedKeyUsage = serverAuth
subjectAltName = $SAN
subjectKeyIdentifier = hash
authorityKeyIdentifier = keyid
EOF
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out "$D/server.key" 2>/dev/null
chmod 600 "$D/server.key"
openssl req -new -key "$D/server.key" -config "$D/server.cnf" -out "$D/server.csr"
openssl x509 -req -in "$D/server.csr" -CA "$D/ca.pem" -CAkey "$D/ca.key" -CAcreateserial -sha256 -days 397 \
    -extfile "$D/server.cnf" -extensions v3 -out "$D/server.pem" 2>/dev/null
rm -f "$D/server.csr"
echo "$SAN" | tr ',' '\n' | sed 's/^[A-Z]*://' > "$D/server.sans"
echo "server certificate for: $(tr '\n' ' ' < "$D/server.sans")"
echo "CA SHA-256: $(openssl x509 -in "$D/ca.pem" -noout -fingerprint -sha256 | cut -d= -f2)"
