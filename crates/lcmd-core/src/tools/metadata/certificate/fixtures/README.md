# Certificate fixtures

Small files for the tests in `../tests.rs`, made by `generate.sh` with
OpenSSL 3.4 or newer (it needs `-not_before`/`-not_after`). Regenerating
makes new keys, so the SHA-256 and SHA-1 fingerprints of `leaf.crt` that the
tests check change: update them in `../tests.rs` after running it.

| File | What |
|---|---|
| `ca.crt` | Self-signed root CA, EC P-256, 2020-01-01 to 2120-01-01, path length 1 |
| `leaf.crt`, `leaf.der` | RSA 2048 server certificate issued by the CA, 2025-01-01 to 2125-01-01, eight alternative names |
| `expired.crt` | Ed25519, 2000-01-01 to 2001-01-01 |
| `future.crt` | EC P-384, 2100-01-01 to 2101-01-01 |
| `chain.pem` | `leaf.crt` then `ca.crt` |
| `chain.p7b`, `chain-pem.p7b` | The chain as PKCS#7, DER and PEM |
| `clear-certs.p12` | PKCS#12: certificates unencrypted, the key shrouded (password `test`) |
| `encrypted.p12` | PKCS#12 with the OpenSSL defaults: certificates and key encrypted (password `test`) |
| `request.csr` | Certificate request with an alternative name |
| `revoked.crl` | CRL of the CA revoking `expired.crt` |
| `public-key.pem` | The leaf's public key |
| `encrypted-key.pem` | EC P-384 key, PKCS#8 encrypted with AES-256-CBC (password `test`) |
| `legacy-encrypted-key.pem` | RSA key in the traditional format, encrypted with AES-128-CBC (password `test`) |

The keys are throwaway test keys and are only committed encrypted; the
unencrypted private keys of the tests are built by hand in `../tests.rs`.
