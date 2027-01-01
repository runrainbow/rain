# What was read

Everything here was written from these, on 2026-12-27.

## On the web

| Page | What was taken from it |
| --- | --- |
| RFC 6749 (OAuth 2.0), rfc-editor.org | sections 2.3.1 (credentials form-encoded, then Basic), 3.1 and 3.2 (no fragment, keep the query, no repeated parameters, an empty value is none), 5.1, 5.2, 10; appendix A's character sets, appendix B |
| RFC 6750 (bearer tokens) | section 2.1's header, 5.3's advice |
| RFC 7636 (PKCE) | sections 4.1, 4.2, 7.1; appendix B's example, a test |
| RFC 8252 (native apps) | sections 7.3, 8.3 (address or `localhost`), 8.4, 8.5 (programs without a secret) |
| RFC 9700 (security best practice) | sections 2.1, 2.4, 4.2, 4.4, 4.5, 4.7: `state` once, S256, mix-up, the password grant |

The grants' form fields and their order are `PART.md`'s. The pages were read through a tool that answers questions about a page, not copied. RFC 6761 (`localhost` is loopback), RFC 9110 (header names and values) and RFC 3986 are from general knowledge.

## In `../shared5`

- `SPEC.md`, `prelude.txt`, `docs/manifest.md`, `docs/testing.md`, `docs/native.md`
- `std/http` (the client, `text.rn`, `url.rn`, `request.rn`, its tests' helper), `std/uri`, `std/json`, `std/base64`: to know what they check and what their messages show
- `std/os/net.rn`, `std/os/ip_address.rn`, `std/tls/tls.rn`, `std/alloc/shared.rn`, `std/alloc/to_s.rn`, `std/os/time_format.rn`: names and behaviour
- `rain-compiler context` on a file requiring `http`, `tls`, `json`, `base64`, `digest`, `uri` and `crypto` (its signatures, for the example's `constant_time_compare`)

`given/flow.rn`, `given/flow.stdout`, `given/certificates` and `API.txt` are from the brief. The tests use the certificates in `tests/fixtures/tls`.

## Not seen

The old `oauth2` drop, Crystal's, or any other OAuth library's source or documentation. Nothing was seen by accident.

---

`BRIEF5.md`, `PART.md`, `API.txt` and `given/` were the task its author got: the rules, the behaviour wanted, the public names and Rain's own tests. `../shared5` held those files of Rain it was allowed to read. None of them is part of the library, and the names of files here were changed when the code moved in.
