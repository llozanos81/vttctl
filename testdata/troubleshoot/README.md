# Test certificates

Throwaway certificates for the troubleshoot TLS tests, generated with
openssl (EC P-256, valid until 2126):

- `ca.der`: "vttctl test CA", self-signed.
- `leaf.der`: example.com and www.example.com, issued by the test CA.
- `leaf.key.der`: the leaf's PKCS#8 private key. It is public on purpose
  and protects nothing.
