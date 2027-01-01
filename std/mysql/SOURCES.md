# Sources

What this driver was written from. No other MySQL or MariaDB client, server, proxy or connector was opened, in any language, and neither was the `std/mysql` that this one replaced.

## MySQL's protocol documentation

All under `https://dev.mysql.com/doc/dev/mysql-server/latest/`. They were read with a tool that answers questions about a page rather than showing it, and it sometimes filled a gap from general knowledge; the values the driver uses were then checked against a real server where that was possible.

| Page | What was taken from it |
| --- | --- |
| `PAGE_PROTOCOL.html`, `page_protocol_basics.html`, `page_protocol_connection_phase.html`, `page_protocol_command_phase.html` | How the parts fit together, and the order of a login |
| `page_protocol_basic_packets.html` | Frames: 3 bytes of size, a number, 16,777,215 bytes at most, an empty frame after a full last one |
| `page_protocol_basic_data_types.html`, `page_protocol_basic_dt_integers.html` | Length-encoded numbers and the kinds of strings |
| `page_protocol_basic_ok_packet.html`, `..._err_packet.html`, `..._eof_packet.html` | Fields of OK, error and EOF, and when an OK stands for an EOF |
| `page_protocol_connection_phase_packets_protocol_handshake_v10.html`, `..._handshake_response.html` | The greeting, the answer, and the request for TLS |
| `group__group__cs__capabilities__flags.html` | Capability bits |
| `page_protocol_connection_phase_authentication_methods.html` | Which login methods there are; how `mysql_native_password` makes its proof |
| `page_caching_sha2_authentication_exchanges.html` | The fast and full paths, and the RSA exchange |
| `page_protocol_connection_phase_packets_protocol_auth_switch_request.html`, `..._auth_more_data.html` | Changing the login method, and extra login data |
| `page_protocol_multi_factor_authentication_methods.html`, `page_protocol_connection_phase_packets_protocol_auth_next_factor_request.html` | How the server asks for a second factor, and that it only does so when the client claims the capability |
| `page_protocol_com_query.html`, `..._com_query_response.html`, `..._com_query_response_text_resultset.html`, `..._text_resultset_column_definition.html` | Text queries, their answers, column descriptions, the request for a local file |
| `page_protocol_com_stmt_prepare.html`, `..._com_stmt_execute.html`, `..._com_stmt_close.html`, `page_protocol_binary_resultset.html` | Prepared statements, parameters, binary values and their NULL bits |
| `page_protocol_com_ping.html`, `page_protocol_com_quit.html` | The two short commands |
| `group__group__cs__column__definition__flags.html`, `field__types_8h.html`, `mysql__com_8h.html` | Column flags, type numbers and status flags (reference pages for the constants, not source listings) |

`..._native_password_authentication.html` was a 404.

## Reference manuals

- MySQL 8.4 Reference Manual: *caching_sha2 pluggable authentication* (when the server needs the whole password, its cache, RSA), *Command options for connecting* (what each `ssl-mode` promises), *Multifactor authentication* (making such accounts).
- MySQL 8.4 Reference Manual, *Server system variables*: `net_buffer_length` (16,384 bytes by default, taken as the limit on a login's messages) and `default_collation_for_utf8mb4` (`utf8mb4_general_ci` up to 5.7, `utf8mb4_0900_ai_ci` since); *Connection character sets*; *SIGNAL* (an error's text has at most 128 characters there).
- MySQL 8.4 C API guide: *prepared statement type codes* and *data structures* (which codes go with which values).
- MariaDB documentation: `connection`, `caching_sha2_password` and `sha256_password` pages (a second description of the same exchanges); *Supported character sets and collations* (the default for `utf8mb4` by version, and the number 45).

## A real server

MySQL 26.10.0 as installed by Homebrew, started from `bin/mysqld` with data in a temporary folder. From the bytes it sent:

- how it writes FLOAT and DOUBLE as text (shortest digits; six for FLOAT; when it turns to an exponent),
- that the text at the end of an OK has its length first even without session tracking, which the page says otherwise,
- that `sha256_password` treats a Unix socket as a line others can read,
- that without the multi-factor capability it calls the right first password wrong, for an account with two factors,
- the numbers of the two `utf8mb4` collations, 255 and 45 (`information_schema.collations`),
- the errors it sends unasked before it hangs up (4031 for an idle client, 1153 for too large a message),
- `tests/fixtures/mysql/session.hex`: a whole session's messages, which the fuzz test damages.

`mysql_native_password` is no longer in this server, so that method was only tested against the fake server, with a proof worked out separately in Python.

Two test plugins that come with the server (`auth_test_plugin.so`) were installed into the throwaway server to have accounts with methods the driver doesn't speak and with two factors. Only the plugin folder's file names were listed.

## Rain

- `rain/SPEC.md`, `rain/docs/testing.md`, `rain/docs/manifest.md` (lines that mention MySQL were filtered out)
- `rain/std/os/`: `net.rn`, `io.rn`, `fiber.rn`, `random.rn`, `time.rn`, and signatures in `file.rn`, `dir.rn`, `os.rn`
- `rain/std/tls/`: `context.rn` (also with the two settings added to it for this driver), `socket.rn`, `rsa.rn`, `tls.rn`, `lib.rn`, and the start of `test/socket_test.rn`
- `rain/std/alloc/array.rn`, `string.rn`, `shared.rn`, `to_s.rn`; signatures in `std/core`, `std/digest`, `std/uri`, `std/crypto/subtle.rn`; one search in `std/http/connection.rn`
- `rain/runtime/rain_rt.c`: how sockets are read and written, and how arrays grow

## Seen by accident

- A heading and a remark in `std/tls/rsa.rn` that name a decision called "MySQL port" and say that MySQL's login methods use OAEP.
- The folder name `mysql` in a listing of `rain/std`.
- A line in the agent's notes about this Mac saying that Rain's standard library holds code from `crystal-mysql`.
- `bench/bench.c`, MySQL's C client's side of the benchmark, is in this folder and was listed and compiled, never opened.

None of these shows any code. The model that wrote this may have seen other drivers in training; nothing was reproduced knowingly, and the structure and names here are its own.
