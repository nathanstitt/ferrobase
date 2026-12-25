# The fixtures of inbound mail

These files are for the tests of inbound SMTP (plan mail-3). They have the licence of the repository (MIT).

## DKIM keys (`dkim/`)

The keys are test keys only. No real domain uses them. The tests use them for the reserved domains `a.test` and
`fwd.test` (RFC 2606). Each `.key` file is a PKCS #8 private key in PEM. Each `.pub` file is the `p=` value of the DKIM
key record: base64, on one line, with no line end.

- `rsa2048.key`, `rsa2048.pub`: RSA, 2048 bits. `p=` is the DER `SubjectPublicKeyInfo`.
- `rsa1024.key`, `rsa1024.pub`: RSA, 1024 bits. `p=` is the DER `SubjectPublicKeyInfo`.
- `ed25519.key`, `ed25519.pub`: Ed25519 (RFC 8463). `p=` is the 32 bytes of the public key (the last 32 bytes of the
  DER `SubjectPublicKeyInfo`).

The keys were made one time, on 2026-12-23, with OpenSSL 4.0.3, by these commands:

```sh
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out rsa2048.key
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:1024 -out rsa1024.key
openssl genpkey -algorithm ED25519 -out ed25519.key
for k in rsa2048 rsa1024; do openssl pkey -in $k.key -pubout -outform DER | base64 | tr -d '\n' > $k.pub; done
openssl pkey -in ed25519.key -pubout -outform DER | tail -c 32 | base64 | tr -d '\n' > ed25519.pub
```

The tests do not need new keys. Do not replace these files.
