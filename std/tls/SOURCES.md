# Sources

Nothing the rules forbid was opened, and nothing was seen by accident. No
other TLS library's source, no OpenSSL `.c` file.

## OpenSSL's manual pages (`man`, OpenSSL 3.5.9)

| Page | What was taken from it |
|---|---|
| SSL_CTX_new, SSL_CTX_set_options, SSL_CTX_set_mode | making a context; options and modes, `AUTO_RETRY` |
| SSL_CTX_set_cert_cb, SSL_CTX_set_client_hello_cb, SSL_CTX_set_tlsext_servername_callback, SSL_SESSION_get0_hostname | when each callback runs on a resumed handshake; what `SSL_get_servername` says when |
| SSL_CTX_set_session_id_context, SSL_CTX_set_session_cache_mode, SSL_CTX_set_num_tickets, SSL_CTX_set_tlsext_ticket_key_cb | sessions and tickets |
| SSL_CTX_set_verify, SSL_get_verify_result, SSL_get0_peer_certificate, SSL_CTX_set1_verify_cert_store | checking the other side |
| X509_VERIFY_PARAM_set_flags (and set1_ip), X509_check_host, X509_STORE_add_cert, X509_check_private_key | names, addresses, purposes, stores |
| SSL_CTX_use_certificate | certificate, key and chain as one |
| SSL_CTX_set_alpn_select_cb | protocol lists, who copies them |
| SSL_CTX_set_cipher_list, SSL_CTX_set_security_level | what's allowed |
| SSL_get_error, SSL_read, SSL_write, SSL_pending, SSL_shutdown, SSL_set_bio, SSL_set_fd, BIO_s_mem | moving bytes, waiting, closing |
| X509_get_signature_info, X509_digest, OBJ_nid2sn, EVP_get_digestbyname | the hash of the server's certificate, for `Socket#server_end_point` (added 2026-12-28 for `std/postgres`, from these pages and RFC 5929) |
| SSL_CTX_set_read_ahead, SSL_CTX_set_split_send_fragment | why reading ahead is off |

Numbers of constants, and whether a function exists, from the public
headers `ssl.h`, `tls1.h`, `bio.h`, `err.h`, `pemerr.h`, `sslerr.h`,
`x509v3.h` and `sha.h` under `/opt/homebrew/opt/openssl@3/include`.
`SSL_certs_clear` has no manual page: its name is from `ssl.h`, and what it
does was found out by a test.

## Specifications

From knowledge, not opened: RFC 8446 (TLS 1.3: records, first message,
starting over, alerts), 5246 (TLS 1.2), 6066 §3 (server name), 7301
(ALPN), 5280 (certificates), 9325 (recommendations), 9525 (names in
certificates), 1035 §2.3.4 (lengths of names), the WHATWG URL standard
("ends in a number"). CVE-2025-68121 as `PART.md` describes it.

## In `../shared5`

`SPEC.md`, `prelude.txt`, `docs/` (native, testing, manifest);
`std/os/net.rn`, `ip_address.rn`, `channel.rn`, `alloc/shared.rn`,
`string.rn`, `array.rn`, `crypto/aes_gcm.rn` (how a drop calls OpenSSL);
`std/http/{http,connection}.rn`, `std/http/client/client.rn` and
`std/mysql/{wire,trust,login}.rn` (how this drop is used).

## In this folder

`given/`: `tls.rn`, `rsa.rn` and `lib.rn` are in `src/` with their examples
changed to `Tls::`, `lib.rn` with declarations added and unused ones
taken out; `programs/`, `fixtures/tls/` and two test files are copies too.

## Programs run

`openssl` (`req`, `x509`, `genpkey`, `s_client`, `s_server`, `ciphers`,
`speed`), macOS's `leaks` and `sample`.

---

`BRIEF5.md`, `PART.md`, `API.txt` and `given/` were the task its author got: the rules, the behaviour wanted, the public names and Rain's own tests. `../shared5` held those files of Rain it was allowed to read. None of them is part of the library, and the names of files here were changed when the code moved in.
