# Thai ID Reader

A privacy-first webpage for reading Thai national ID cards with PC/SC smart-card
readers such as the ACR40U. Card data is read by a small local bridge and shown
in the browser; it is not uploaded or stored by the app.

## 1. Start the webpage

Requires Node.js 22.13 or newer.

```bash
npm install
npm run dev
```

Open <http://localhost:3000>.

## 2. Start the local reader bridge

Install the operating-system driver for your reader first. Windows includes its
PC/SC service. On macOS, a compatible CCID reader normally works through the
built-in SmartCardServices framework. Linux requires pcscd and libpcsclite.

In a second terminal:

```bash
cd bridge
cargo run --release
```

Keep the bridge running, connect the reader, insert a Thai national ID card,
then press **อ่านข้อมูลบัตร** on the webpage.

When started in a terminal, the bridge shows a live dashboard (built with
[ratatui](https://ratatui.rs)) with the server address, reader and card status,
read counters, and a scrollable activity log. Press **q** to quit, **c** to
clear the log, and **↑/↓** to scroll. When it runs without a terminal (piped
output or a service manager) it falls back to plain line logging on stdout.

The bridge is written in Rust and builds as a standalone executable:

```bash
cd bridge
cargo build --release
./target/release/thai-id-bridge
```

On Windows the executable is `target\release\thai-id-bridge.exe`.

By default, requests are accepted only from the deployed Thai ID Reader site
and local development on port 3000. Additional trusted origins can be supplied
as a comma-separated `THAI_ID_ALLOWED_ORIGINS` environment variable.

## How it works

- The webpage checks `http://127.0.0.1:38500` for a local reader.
- The bridge talks to the reader using PC/SC and standard Thai ID APDU commands.
- It returns citizen ID, Thai/English name, birth date, gender, issuer, card
  issue/expiry dates, and address.
- Nothing is written to disk or sent to the hosted site.

The `POST /read` response includes both normalized full names (`fullNameTh`,
`fullNameEn`) and their parsed components (`titleTh`, `firstNameTh`,
`lastNameTh`, `titleEn`, `firstNameEn`, `lastNameEn`). Thai ID `#` name
delimiters are parsed before the normalized full-name values are produced.

## Troubleshooting

- If the page says the local service is unavailable, start the bridge.
- If the reader is missing, install its driver and reconnect it.
- If the card is missing, insert it chip-first and wait for the reader light.
- Close other smart-card software that may have exclusive access to the reader.
- Rust and Cargo are required to build from source.
- On Debian/Ubuntu, install `pkg-config` and `libpcsclite-dev`; ensure `pcscd`
  is running.

Do not treat card data as proof that the cardholder is physically present or
that the card is genuine. Add identity verification and appropriate consent
controls before using this in a production workflow.
