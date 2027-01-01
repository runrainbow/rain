#!/bin/sh
# Regenerates the TLS test certificates in this folder. They are for tests
# only: the private keys are public, so never trust ca.pem anywhere else.
#
#   ca.pem            "Rain Test CA", trusted by the tests
#   localhost.pem     localhost and 127.0.0.1, signed by the CA (the default server)
#   a.test.pem        a.test, signed by the CA
#   b.test.pem        b.test, signed by an intermediate; the file holds both
#   client.pem        a client certificate, signed by the CA
#   other-ca.pem      a CA the tests don't trust
#   untrusted.pem     localhost, signed by other-ca
#   names.test.pem    SANs a.test, *.B.Test, an IP and an e-mail, then the
#                     intermediate (Tls.certificate_names)
#   rsa.key           an RSA 2048 key pair for Tls::PublicKey and PrivateKey,
#   rsa.pub.pem       its public half (what MySQL's public_key.pem holds)
#   rsa-encrypted.key rsa.key encrypted with the password "secret"
#
# Each NAME.pem has its key in NAME.key. Needs OpenSSL 3's `openssl`.
set -e
cd "$(dirname "$0")"
OPENSSL=${OPENSSL:-openssl}
DAYS=36500

key() { "$OPENSSL" genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out "$1.key"; }

ca() { # name, subject, signer (empty for self-signed)
  key "$1"
  if [ -z "$3" ]; then
    "$OPENSSL" req -x509 -new -key "$1.key" -subj "/CN=$2" -days $DAYS -out "$1.pem" \
      -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign"
  else
    "$OPENSSL" req -new -key "$1.key" -subj "/CN=$2" -out "$1.csr"
    printf 'basicConstraints=critical,CA:TRUE,pathlen:0\nkeyUsage=critical,keyCertSign,cRLSign\n' > "$1.ext"
    "$OPENSSL" x509 -req -in "$1.csr" -CA "$3.pem" -CAkey "$3.key" -CAcreateserial -days $DAYS -extfile "$1.ext" -out "$1.pem"
    rm -f "$1.csr" "$1.ext"
  fi
}

leaf() { # name, subject, subjectAltName, signer, extendedKeyUsage
  key "$1"
  "$OPENSSL" req -new -key "$1.key" -subj "/CN=$2" -out "$1.csr"
  printf 'basicConstraints=CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=%s\n' "$5" > "$1.ext"
  [ -n "$3" ] && printf 'subjectAltName=%s\n' "$3" >> "$1.ext"
  "$OPENSSL" x509 -req -in "$1.csr" -CA "$4.pem" -CAkey "$4.key" -CAcreateserial -days $DAYS -extfile "$1.ext" -out "$1.pem"
  rm -f "$1.csr" "$1.ext"
}

ca ca "Rain Test CA"
ca intermediate "Rain Test Intermediate" ca
ca other-ca "Untrusted Test CA"
leaf localhost localhost "DNS:localhost,IP:127.0.0.1" ca serverAuth
leaf a.test a.test "DNS:a.test" ca serverAuth
leaf b.test b.test "DNS:b.test" intermediate serverAuth
cat intermediate.pem >> b.test.pem
leaf client "Rain Test Client" "" ca clientAuth
leaf untrusted localhost "DNS:localhost,IP:127.0.0.1" other-ca serverAuth
leaf names.test names.test "DNS:a.test,IP:127.0.0.1,DNS:*.B.Test,email:admin@a.test" intermediate serverAuth
cat intermediate.pem >> names.test.pem
rm -f *.srl
"$OPENSSL" genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out rsa.key
"$OPENSSL" pkey -in rsa.key -pubout -out rsa.pub.pem
"$OPENSSL" pkey -in rsa.key -aes256 -passout pass:secret -out rsa-encrypted.key
