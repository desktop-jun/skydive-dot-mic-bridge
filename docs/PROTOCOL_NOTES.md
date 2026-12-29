# Protocol Notes (Read-Only)

These notes summarise the **read-only** protocol knowledge used by `smb-dji`, derived from permissively licensed reference implementations and public documentation. Nothing in this document is a write/firmware/setting instruction, and the project does not implement any setting, storage, clock, or firmware command.

> **Source hygiene:** The GPL-3.0 project `piedol/lavdeck` was **not referenced, fetched, or copied**. Only the three permissively licensed repositories below and the public `miccontrol.app` documentation were used.

## 1. Reference sources

| Source | URL | Verified commit (HEAD) | License |
| --- | --- | --- | --- |
| `qubik89/MicControl-APP` | https://github.com/qubik89/MicControl-APP | `fb768ab2ac91764a2cd4d2314ebae69ae4d2e0f7` (main, 2026-12-21) | The Unlicense |
| `ShadowBitBasher/DJI-Mic-Control` | https://github.com/ShadowBitBasher/DJI-Mic-Control | `9ba76880807a71d4eaba74c785dbee186a98f43b` (main, 2026-07-11) | The Unlicense |
| `usokawa/dji-mic-mo` | https://github.com/usokawa/dji-mic-mo | `7c2dd5b0262f35b475193224fca2681d75987e9c` (main, 2026-08-26) | BSD-2-Clause |
| miccontrol.app documentation | https://miccontrol.app/en/dji-mic-mini-2s-computer/ | Public page (retrieved 2026-12) | Documentation; used for public facts only |

License file checksums recorded during the survey:

- The Unlicense (`LICENSE`, 1,235 bytes) SHA-256 `436A6D536138F203AC333858CFF92A568BE62797752B3ADB94BCAA0F6FFE7EF6` — identical in both Unlicense repositories.
- BSD-2-Clause (`LICENSE.md`, 1,275 bytes) SHA-256 `4785206F1293EEC4305951F714C575A6A6726B670E784E1030A0EE0D3255283D` — `usokawa/dji-mic-mo`.

All three reference projects use **USB Bulk** for DUML and none documents HID usage for DUML. The HID COL01 button observation used by this project was made by this team on real hardware (see [COMPATIBILITY.md](COMPATIBILITY.md)).

## 2. USB interfaces and endpoints

| Receiver | PID | Control interface | Alt setting | Bulk endpoints | Notes |
| --- | --- | --- | --- | --- | --- |
| Standard RX (Mic Mini 2S / Mic 3) | `2CA3:4015`, `2CA3:4115` | Interface 4 (`com.dji.mic`, class `ff/f0/01`) | 1 (required) | Mic Mini 2S: `0x04` OUT / `0x84` IN; Mic 3: `0x01` OUT / `0x81` IN | Real hardware: PID `4015`, IF 4 alt 1, EP `0x04`/`0x84`; MI_04 unbound, Code 28 |
| Mobile RX (DJI Mic Mini) | `2CA3:4011` | Interface 6 | 0 | `0x06` OUT / `0x86` IN | Not tested on hardware by this project |

Other observations:

- The audio function (MI_01, USB Audio Class) is independent of the control interface. On the test machine the Windows capture endpoint was 2 channels, 48 kHz, 24-bit.
- On the standard RX, COL01 (UsagePage `0x000C`, Usage `0x0001`) is the collection that carries the lower link-button report (`ReportID 0x06`, `06 01` / `06 00`). COL03 (`UP=0xFF90`, `ReportID 0x55`) was not used for DUML by any reference project.
- Interfaces and endpoints are discovered from USB descriptors at runtime; the endpoint numbers above are observations, not hard-coded requirements.

## 3. DUML frame format

```
byte  0      : 0x55 (sync)
byte  1      : total frame length
byte  2      : 0x04 (header version / length marker)
byte  3      : CRC-8, polynomial 0x31 reflected, init 0xEE, over bytes 0..2
byte  4      : sender   (0x02 host, 0x5A receiver)
byte  5      : receiver (0x5A host attribute, 0x02 device)
bytes 6..7   : sequence number (little-endian)
byte  8      : frame type (0x40 host command with ACK request, 0x00 push, 0x80 ACK/response)
bytes 9..10  : cmd_set, cmd_id
bytes 11..   : payload
tail         : CRC-16, polynomial 0x8408 reflected
               v1 init 0x0000, residue 0xBB01
               v2 init 0x3692, residue 0x0000
```

- v1 host commands are 19 bytes; v2 host commands are 22 bytes and target-addressed. In the v2 target field, `0x0000` = receiver, `0xFFFF` = broadcast, `0x0001` / `0x0002` = TX bitmask.
- ACKs are 14 bytes.
- The Mic 3 may drop the first command, so a resend may be needed (not used in passive mode).
- Dialect detection: a status push with `frame[11] == 0x00` indicates v1; `frame[11] == 0x03` indicates v2.

## 4. Passive push messages (received, never sent by the host)

### v2 status push (`0x5B / 0x03`)

- Length: fixed 52-byte header + 32 bytes per TX slot + 2-byte CRC → 54 / 86 / 118 bytes for 0 / 1 / 2 TXs.
- Header fields include the TX connectivity bitmask at `frame[44]`, flags for noise cancelling / audio / safety track, and gain values (`frame[21] & 0x04` = Stereo, `frame[48] & 0x40` = Safety Track).
- Each 32-byte TX slot carries unit/slot, mute, battery gauge (3-bit, inverted), charging, recording, and gain. The parser in `smb-core`/`smb-dji` treats unknown bytes conservatively and records changes via `UnknownFrameTracker`.

### v2 identity push

- Length: 70 / 124 / 178 bytes depending on TX count.
- Record layout: `[tag:1][unit:1][reserved:3][length:1][data:length]`.
- Tag `0x01`: identity record — 4 bytes firmware + 14-byte ASCII serial; unit `0` = RX, units `1` / `2` = TX slots.
- Tag `0x06`: product name (e.g. `DJI Mic Mini 2`, `DJI Mic Mini 2S`).

### v2 level push (`0x05`) and keepalive (`0x5B / 0x04`)

- Level push arrives at about 10 Hz.
- Keepalive is periodic.

### v1 heartbeat (`2CA3:4011`)

- About 2 Hz, carrying state, level, firmware, and a 14-byte serial. Battery and mute are not documented for v1.

### Get version response and model detection

- Get version hardware name `DM303_RX` = DJI Mic 3; `DM203_RX` = Mic Mini 2S.
- For `4011`, the model is derived from the identity `0x06` product-name record.
- The response parser in `smb-dji::duml` only parses these responses; it does not construct requests other than the single allow-listed Get version.

## 5. Allowlist and forbidden commands

Allowed, read-only, host-to-device operations (the only ones expressible in code):

| Operation | `(cmd_set, cmd_id)` | Use |
| --- | --- | --- |
| `PassiveListenOnly` | — | Sends nothing; listens to unsolicited pushes |
| `DumlV2GetVersion` | `(0x00, 0x01)` | Version/model query; one 22-byte v2 frame per explicit request (`build_get_version_v2`) |

Forbidden by fail-closed policy (not exhaustive; anything unlisted is also forbidden):

- `0x0033` clock sync (write), `0x0007` TX storage format (destructive), `0x5B/0x01` generic setting write.
- `0x0037`, `0x0038`, `0x000F`, `0x0003`/`0x0303`, `0x000A`/`0x030A`, `0x0010`, `0x0008`, `0x0021`, `0x001E`, `0x0020`, `0x0023`, `0x0039`, `0x0026`, `0x0027`, `0x0009`, `0x0002`, `0x000B`, `0x0004`, `0x000C`, `0x002A`, `0x002B`, `0x002E`, `0x0024`, `0x002C`, `0x0029` and equivalents under the `0x03` setting set.
- All firmware update / DFU commands.

See [SAFETY.md](SAFETY.md) for the human-readable list and how `AllowedReadOnlyCommand` / `AllowlistedCommandFrame` enforce it.

## 6. What was *not* found in the protocol

- **No link-button event in DUML.** None of the reference materials documents a short/double/long press event for the lower link button over the Bulk DUML protocol.
- **Button presses are observed over HID COL01** (Consumer `0x00E9`, `ReportID 0x06`) on the standard RX; this is an RX-level event with no TX slot or serial.
- **Serial numbers are obtainable** over Bulk (14-character ASCII) when the control interface is accessible; the HID-only path has no serial.
- **MAC addresses are not available over USB** according to the reference material.
- **Charging-case serials** can be identical across TXs; they cannot be used as unique transmitter identity.
- **Rapid double press** was not emitted over HID on real hardware. Long press was not observed either.
- **Battery / mute telemetry for v1 (`4011`)**: not documented in the reference material.

## 7. Public documentation notes

- The `miccontrol.app` page documents optional WinUSB binding via Zadig on the control interface and notes that its Windows build was "not yet tested on hardware" at the time of retrieval. This project treats the real Bulk path after binding as **unverified** as well.
- No official DJI SDK or documented DUML command list was used. The protocol knowledge comes solely from the three permissively licensed projects above.

## 8. License statement

- `qubik89/MicControl-APP` — The Unlicense.
- `ShadowBitBasher/DJI-Mic-Control` — The Unlicense.
- `usokawa/dji-mic-mo` — BSD-2-Clause (copyright notice and license text retained/referenced in [THIRD_PARTY_NOTICES.md](../THIRD_PARTY_NOTICES.md)).
- `piedol/lavdeck` — GPL-3.0. **Not used.**

No source code from the reference projects was copied into this repository. The references informed protocol understanding, and the implementations here were written independently in Rust. See [THIRD_PARTY_NOTICES.md](../THIRD_PARTY_NOTICES.md) for the full notices.
