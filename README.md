# SMS Bridge

Read your phone's SMS on the desktop without picking it up — and reply from the
keyboard. A small [Iced](https://iced.rs) GUI that talks to the
[SMS Gate](https://sms-gate.app) **Local Server API** running on your Android
phone.

SMS only by design: RCS isn't reachable through a third-party gateway on Android.

## How it works

- Pure HTTP client against the SMS Gate Local Server API — no inbound webhook
  server, no TLS certs.
- One fetch path, two triggers:
  - a 10-minute background timer (keeps conversations warm), and
  - a manual **Refresh** button (the 2FA moment).
- Sending via `POST`.

## Configure

Credentials are read from the environment so they never live in source:

```sh
export SMSGATE_URL="http://192.168.1.42:8080"   # your phone's Local Server base URL (or Tailscale IP)
export SMSGATE_USER="your_user"
export SMSGATE_PASS="your_pass"
```

## Run

```sh
cargo run
```

## Note on the API schema

The SMS Gate Local Server's inbound-read endpoint and JSON shape have shifted
across versions. The HTTP paths and the `Sms` struct fields in
[`src/main.rs`](src/main.rs) are a best-effort default and are intentionally
lenient (unknown fields ignored, missing fields defaulted). If messages don't
appear, open your gateway's OpenAPI spec (the app shows the local base URL) and
confirm the listing path and response fields — it's a one-place change.
