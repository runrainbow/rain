# How the OAuth 2.0 client is put together

## Files

| File | What's in it |
| --- | --- |
| `oauth2.rn` | the drop's page (the whole sign-in, why `state` and PKCE), `AuthScheme`, `TokenError` |
| `client.rn` | `Client`: the authorize URL, the grants, the token request |
| `address.rn` | what a configured address means, and which hosts are this machine |
| `answer.rn` | what a token endpoint's answer means |
| `access_token.rn` | `AccessToken`, and arithmetic on `Time` that stops at its ends |
| `pkce.rn`, `session.rn` | `Pkce`, `Session` |
| `text.rn` | text for messages and `inspect`: escaped, cut, secrets hidden |

`test/helper.rn` is the hostile token server: it answers with any bytes and keeps what it was sent. `tests/run-pass/oauth2/flow.rn` signs in from beginning to end.

## Where a request goes

`locate` reads the configured address once, with `Uri.parse`. A path gets the client's scheme, host and port as parts, so nothing in `host` is ever read as another part of a URL. `token_endpoint` then either refuses the `Uri` or gives it, and the request is made from that value alone: host, port and `request_target`. The text isn't looked at again, except to refuse more (spaces and control characters, which `Uri.parse` drops at the ends, and any `@`).

Plain HTTP needs a host that is this machine whatever a resolver says. An address in its usual form is one if it's in 127.0.0.0/8 or is `::1`. `127.1`, `0x7f.1`, `2130706433` and `localhost.` are names to us, so they're refused. `localhost` itself is never looked up: a wrong `/etc/hosts` or a DNS server could send it anywhere, so the connection is made to 127.0.0.1 and, only if that refuses it, to `::1`. (A refused connection has had nothing sent on it, so no code is spent twice.) The `host` header still says `localhost`.

No refusal quotes the address. The user name, the query, or a password typed in the wrong field would end up in a log.

`get_authorize_uri` can't return an error. So what isn't a path or a web address is written as a path on `host`, where it's harmless and visibly wrong, a host's odd characters are percent-encoded, and a URL's user name is dropped, which leaves the host the browser goes to as the one that's read. The query is put together from pieces that are each encoded, before the URI's own.

## What an answer means

`read_answer` asks, in order: is it a JSON object; does it say `error`, whatever the status; is it 2xx with a token. Everything else has no token. `error` that's neither null nor text, beside a token, is a refusal too.

The answer is parsed once by `Json.parse`. That keeps the last of two members with one name, so `names_twice?` counts the commas of the object and compares them with the members kept. It's one pass over the text and finds names written with escapes too.

Time is taken before the request, so a token's end is never put later than the server meant.

`expires_in`: a fraction is rounded down, a negative number is a token that has ended, one past `Int64` is the largest `Int64`, and text is read as JSON reads a number. Anything else is an error. `expires_at` is at most `Duration::MAX` from now, and stops at the ends of `Time`; `later` compares with a time a span away from the end, because `Time#since` itself overflows for times that far apart.

## Secrets

`shown` writes what a server said: one pass that escapes, replaces and stops at the limit. Doing the three apart goes wrong: cutting first can leave half a secret, replacing one secret after another can take the text of the first replacement apart or make the text grow. The secrets it looks for are those the request held, plain and form-encoded, and the Basic credentials, longest first. One exception: an `error` of small letters and `_` keeps a match shorter than 8 bytes, so that a password such as `grant` doesn't turn `invalid_grant` into something no program knows.

`inspect` is written by hand for the four types. There's no `to_s`, so `"#{token}"` doesn't compile.

`Pkce.generate` wipes its random bytes. Strings can't be wiped in Rain, so tokens, secrets and forms stay in freed memory until it's used again.

## Not done

- `iss` (RFC 9207), DPoP, `private_key_jwt`, device codes, revocation, discovery: not in the interface. `make_token_request` is the way to other grants.
- Checking an ID token. `extra` has it as it came.
- A `ClientError` from `Http::Client` may quote up to 100 characters of a malformed answer's head; secrets aren't looked for there.

---

`BRIEF5.md`, `PART.md`, `API.txt` and `given/` were the task its author got: the rules, the behaviour wanted, the public names and Rain's own tests. `../shared5` held those files of Rain it was allowed to read. None of them is part of the library, and the names of files here were changed when the code moved in.
