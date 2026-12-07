# str0m RustCrypto provider

Based on the source of str0m-rust-crypto 0.7.0 at commit
5f2183ce7c67117cd1960dfeb11bed11fc188b66 in algesten/str0m.
Dual licensed under MIT and Apache-2.0. See the accompanying license files.

The local package uses dimpl with the RustCrypto feature and generates DTLS
certificates with rcgen/ring. This avoids dimpl's rcgen feature, which currently
also enables and compiles AWS-LC. The SRTP, STUN hash, and DTLS transport code
come from upstream. Keep this package in sync with str0m's provider interface
when upgrading str0m or dimpl.
