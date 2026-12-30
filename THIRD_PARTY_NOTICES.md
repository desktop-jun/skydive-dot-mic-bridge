# Third-Party Notices

This file lists the licences of the reference projects consulted while researching the DJI read-only protocol, and of the Rust crates used by this workspace.

## 1. This project

Skydive + Dot Mic Bridge (`crates/smb-core`, `crates/smb-dji`, `crates/smb-skydive`, `crates/smb-skydive-helper`, `crates/smb-app`, `crates/smb-diag`, including the original icons under `crates/smb-app/assets/icons/`) is licensed under the **MIT License**. See [LICENSE](LICENSE):

```
MIT License

Copyright (c) 2026 SkydiveMIC contributors
```

## 2. Reference projects (protocol knowledge only)

The following permissively licensed projects were consulted to understand the DJI receiver's read-only USB protocol. **No source code from these projects was copied into this repository**; they informed protocol understanding and the implementation here was written independently in Rust. The notices are retained for attribution.

### 2.1 `qubik89/MicControl-APP`

- URL: https://github.com/qubik89/MicControl-APP
- Verified commit: `fb768ab2ac91764a2cd4d2314ebae69ae4d2e0f7` (branch `main`, commit date 2026-12-21)
- License: **The Unlicense** (`LICENSE`, 1,235 bytes, SHA-256 `436A6D536138F203AC333858CFF92A568BE62797752B3ADB94BCAA0F6FFE7EF6`)
- Used for: USB interface layout, DUML frame structure and read-only status push decoding notes.

```
This is free and unencumbered software released into the public domain.

Anyone is free to copy, modify, publish, use, compile, sell, or
distribute this software, either in source code form or as a compiled
binary, for any purpose, commercial or non-commercial, and by any
means.

In jurisdictions that recognize copyright laws, the author or authors
of this software dedicate any and all copyright interest in the
software to the public domain. We make this dedication for the benefit
of the public at large and to the detriment of our heirs and
successors. We intend this dedication to be an overt act of
relinquishment in perpetuity of all present and future rights to this
software under copyright law.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.
IN NO EVENT SHALL THE AUTHORS BE LIABLE FOR ANY CLAIM, DAMAGES OR
OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE,
ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR
OTHER DEALINGS IN THE SOFTWARE.

For more information, please refer to <https://unlicense.org>
```

### 2.2 `ShadowBitBasher/DJI-Mic-Control`

- URL: https://github.com/ShadowBitBasher/DJI-Mic-Control
- Verified commit: `9ba76880807a71d4eaba74c785dbee186a98f43b` (branch `main`, commit date 2026-07-11)
- License: **The Unlicense** (`LICENSE`, 1,235 bytes, SHA-256 `436A6D536138F203AC333858CFF92A568BE62797752B3ADB94BCAA0F6FFE7EF6`)
- Used for: USB interface layout, DUML frame structure and read-only status push decoding notes. The Unlicense text is identical to section 2.1.

### 2.3 `usokawa/dji-mic-mo`

- URL: https://github.com/usokawa/dji-mic-mo
- Verified commit: `7c2dd5b0262f35b475193224fca2681d75987e9c` (branch `main`, commit date 2026-08-26)
- License: **BSD-2-Clause** (`LICENSE.md`, 1,275 bytes, SHA-256 `4785206F1293EEC4305951F714C575A6A6726B670E784E1030A0EE0D3255283D`)
- Used for: USB interface/endpoint notes, DUML frame and status/identity push layout, and notes on serial availability.

```
Copyright (c) 2026 usokawa_.

Redistribution and use in source and binary forms, with or without modification, are permitted provided that the following conditions are met:

1. Redistributions of source code must retain the above copyright notice, this list of conditions and the following disclaimer.

2. Redistributions in binary form must reproduce the above copyright notice, this list of conditions and the following disclaimer in the documentation and/or other materials provided with the distribution.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

### 2.4 Public documentation

- `miccontrol.app` — https://miccontrol.app/en/dji-mic-mini-2s-computer/ — consulted for the publicly documented optional WinUSB/Zadig notes and Windows hardware-testing caveats. Used for factual context only.

### 2.5 Not used — GPL-3.0

`piedol/lavdeck` is licensed under **GPL-3.0**. It was **not referenced, fetched, copied, or linked** in any form. No GPL-licensed code, text, or derived content exists in this repository, and the project does not depend on it.

## 3. Rust dependencies

Resolved from `Cargo.lock` via `cargo metadata --locked --filter-platform x86_64-pc-windows-msvc` (67 third-party packages; workspace crates `smb-app`, `smb-core`, `smb-diag`, `smb-dji`, `smb-skydive`, `smb-skydive-helper` are MIT as above). Only the Windows x64 build target is listed: `Cargo.lock` also records `wry` dependencies for other platforms, which are never compiled or distributed here. License identifiers are exactly as declared in each crate's `Cargo.toml`.

| Crate | Version | License |
| --- | --- | --- |
| anstream | 1.0.1 | MIT OR Apache-2.0 |
| anstyle | 1.0.15 | MIT OR Apache-2.0 |
| anstyle-parse | 1.0.1 | MIT OR Apache-2.0 |
| anstyle-query | 1.1.6 | MIT OR Apache-2.0 |
| anstyle-wincon | 3.0.12 | MIT OR Apache-2.0 |
| bytes | 1.12.2 | MIT |
| clap | 4.6.10 | MIT OR Apache-2.0 |
| clap_builder | 4.6.10 | MIT OR Apache-2.0 |
| clap_derive | 4.6.9 | MIT OR Apache-2.0 |
| clap_lex | 1.1.2 | MIT OR Apache-2.0 |
| colorchoice | 1.0.6 | MIT OR Apache-2.0 |
| cookie | 0.18.4 | MIT OR Apache-2.0 |
| deranged | 0.5.9 | MIT OR Apache-2.0 |
| dpi | 0.1.2 | Apache-2.0 AND MIT |
| dunce | 1.0.5 | CC0-1.0 OR MIT-0 OR Apache-2.0 |
| heck | 0.5.0 | MIT OR Apache-2.0 |
| http | 1.6.0 | MIT OR Apache-2.0 |
| is_terminal_polyfill | 1.70.2 | MIT OR Apache-2.0 |
| itoa | 1.0.19 | MIT OR Apache-2.0 |
| memchr | 2.8.4 | Unlicense OR MIT |
| num-conv | 0.2.2 | MIT OR Apache-2.0 |
| once_cell_polyfill | 1.70.2 | MIT OR Apache-2.0 |
| powerfmt | 0.2.1 | MIT OR Apache-2.0 |
| proc-macro2 | 1.0.107 | MIT OR Apache-2.0 |
| quote | 1.0.47 | MIT OR Apache-2.0 |
| raw-window-handle | 0.6.2 | MIT OR Apache-2.0 OR Zlib |
| serde | 1.0.230 | MIT OR Apache-2.0 |
| serde_core | 1.0.230 | MIT OR Apache-2.0 |
| serde_derive | 1.0.230 | MIT OR Apache-2.0 |
| serde_json | 1.0.157 | MIT OR Apache-2.0 |
| strsim | 0.11.1 | MIT |
| syn | 2.0.119 | MIT OR Apache-2.0 |
| syn | 3.0.10 | MIT OR Apache-2.0 |
| thiserror | 2.0.24 | MIT OR Apache-2.0 |
| thiserror-impl | 2.0.24 | MIT OR Apache-2.0 |
| time | 0.3.55 | MIT OR Apache-2.0 |
| time-core | 0.1.9 | MIT OR Apache-2.0 |
| time-macros | 0.2.32 | MIT OR Apache-2.0 |
| unicode-ident | 1.0.27 | (MIT OR Apache-2.0) AND Unicode-3.0 |
| utf8parse | 0.2.2 | Apache-2.0 OR MIT |
| version_check | 0.9.5 | MIT/Apache-2.0 |
| webview2-com | 0.39.1 | MIT |
| webview2-com-macros | 0.8.1 | MIT |
| webview2-com-sys | 0.39.1 | MIT |
| windows | 0.56.0 | MIT OR Apache-2.0 |
| windows | 0.62.2 | MIT OR Apache-2.0 |
| windows-collections | 0.3.2 | MIT OR Apache-2.0 |
| windows-core | 0.56.0 | MIT OR Apache-2.0 |
| windows-core | 0.62.2 | MIT OR Apache-2.0 |
| windows-future | 0.3.2 | MIT OR Apache-2.0 |
| windows-implement | 0.56.0 | MIT OR Apache-2.0 |
| windows-implement | 0.60.2 | MIT OR Apache-2.0 |
| windows-interface | 0.56.0 | MIT OR Apache-2.0 |
| windows-interface | 0.59.3 | MIT OR Apache-2.0 |
| windows-link | 0.101.0 | MIT OR Apache-2.0 |
| windows-link | 0.2.1 | MIT OR Apache-2.0 |
| windows-numerics | 0.3.1 | MIT OR Apache-2.0 |
| windows-result | 0.1.2 | MIT OR Apache-2.0 |
| windows-result | 0.4.1 | MIT OR Apache-2.0 |
| windows-strings | 0.5.1 | MIT OR Apache-2.0 |
| windows-sys | 0.101.0 | MIT OR Apache-2.0 |
| windows-targets | 0.52.6 | MIT OR Apache-2.0 |
| windows-threading | 0.2.1 | MIT OR Apache-2.0 |
| windows-version | 0.1.7 | MIT OR Apache-2.0 |
| windows_x86_64_msvc | 0.52.6 | MIT OR Apache-2.0 |
| wry | 0.58.2 | Apache-2.0 OR MIT |
| zmij | 1.0.23 | MIT |

Notes:

- `unicode-ident` carries an additional `Unicode-3.0` license requirement in addition to MIT/Apache-2.0.
- `dpi` is `Apache-2.0 AND MIT`: parts derived from `rust-lang/libm` are MIT (`LICENSE-LIBM-MIT` in the crate).
- Where a crate offers alternatives (`OR`), this project uses it under the MIT or Apache-2.0 option.
- No crate in the listed dependency graph uses a copyleft license (GPL/LGPL/AGPL).

### 3.1 Microsoft WebView2 SDK loader

`webview2-com-sys` ships Microsoft's `WebView2LoaderStatic.lib`, which is statically linked into `smb-app.exe`. It is covered by the Microsoft WebView2 SDK license (BSD-3-Clause style), whose text was taken from the `Microsoft.Web.WebView2` NuGet package 1.0.3650.58 (the bundled `.lib` does not byte-match that package version, so its exact SDK version is not stated here) and is in [licenses/WebView2-SDK-BSD-3-Clause.txt](licenses/WebView2-SDK-BSD-3-Clause.txt). The WebView2 **Runtime** itself is not redistributed; it is the copy already installed on the user's Windows.

## 4. License texts

The full license texts covering the crates in section 3 (and the BSD-2-Clause reference project in section 2.3) are included in the `licenses/` directory:

| File | License |
| --- | --- |
| [licenses/MIT.txt](licenses/MIT.txt) | MIT License |
| [licenses/Apache-2.0.txt](licenses/Apache-2.0.txt) | Apache License 2.0 |
| [licenses/Unicode-3.0.txt](licenses/Unicode-3.0.txt) | Unicode License v3 (applies to `unicode-ident`) |
| [licenses/Unlicense.txt](licenses/Unlicense.txt) | The Unlicense (applies to `memchr`, and the two Unlicense reference projects) |
| [licenses/BSD-2-Clause.txt](licenses/BSD-2-Clause.txt) | BSD 2-Clause License (applies to `usokawa/dji-mic-mo`) |
| [licenses/WebView2-SDK-BSD-3-Clause.txt](licenses/WebView2-SDK-BSD-3-Clause.txt) | Microsoft WebView2 SDK license (applies to the statically linked WebView2 loader) |

For dual-licensed crates the recipient may choose either license. The MIT and Apache-2.0 texts are the standard texts as distributed by the respective crates; no modifications were made. The project's own license is [LICENSE](LICENSE).

These license files and this notice are attached to every release alongside the compiled binaries (`smb-app.exe`; optional extras `smb-skydive-helper.exe` and `smb-diag.exe`). `smb-app.exe` is a single self-contained file: its embedded helper mode (`smb-app.exe --skydive-helper`) is built from the same workspace crates listed above and adds no third-party packages beyond them.

## 5. Dependency authors and copyright notices

Authors are as declared in each crate's `Cargo.toml` (via `cargo metadata --locked`); copyright lines are as found in the crate's own license files where present. `(not declared in Cargo.toml)` means the crate declares no author field; `(no separate Copyright line in license file)` means the license file carries the license text without a separate copyright line.

| Crate | Version | Authors (Cargo.toml) | Copyright notice (license file) |
| --- | --- | --- | --- |
| anstream | 1.0.1 | (not declared in Cargo.toml) | Copyright (c) Individual contributors |
| anstyle | 1.0.15 | (not declared in Cargo.toml) | Copyright (c) Individual contributors |
| anstyle-parse | 1.0.1 | (not declared in Cargo.toml) | Copyright (c) Individual contributors |
| anstyle-query | 1.1.6 | (not declared in Cargo.toml) | Copyright (c) Individual contributors |
| anstyle-wincon | 3.0.12 | (not declared in Cargo.toml) | Copyright (c) Individual contributors |
| bytes | 1.12.2 | Carl Lerche <me@carllerche.com>; Sean McArthur <sean@seanmonstar.com> | Copyright (c) 2018 Carl Lerche |
| clap | 4.6.10 | (not declared in Cargo.toml) | Copyright (c) Individual contributors |
| clap_builder | 4.6.10 | (not declared in Cargo.toml) | Copyright (c) Individual contributors |
| clap_derive | 4.6.9 | (not declared in Cargo.toml) | Copyright (c) Individual contributors |
| clap_lex | 1.1.2 | (not declared in Cargo.toml) | Copyright (c) Individual contributors |
| colorchoice | 1.0.6 | (not declared in Cargo.toml) | Copyright (c) Individual contributors |
| cookie | 0.18.4 | Sergio Benitez <sb@sergio.bz>; Alex Crichton <alex@alexcrichton.com> | Copyright 2017 Sergio Benitez; Copyright 2014 Alex Chricton; Copyright (c) 2017 Sergio Benitez; Copyright (c) 2014 Alex Crichton |
| deranged | 0.5.9 | Jacob Pratt <jacob@jhpratt.dev> | Copyright 2024 Jacob Pratt et al.; Copyright (c) 2024 Jacob Pratt et al. |
| dpi | 0.1.2 | (not declared in Cargo.toml) | Copyright (c) 2018 Jorge Aparicio; Copyright © 2005-2020 Rich Felker, et al.; Copyright © 1993,2004 Sun Microsystems or; Copyright © 2003-2011 David Schultz or; Copyright © 2003-2009 Steven G. Kargl or; Copyright © 2003-2009 Bruce D. Evans or; Copyright © 2008 Stephen L. Moshier or |
| dunce | 1.0.5 | Kornel <kornel@geekhood.net> | (no separate Copyright line in license file) |
| heck | 0.5.0 | (not declared in Cargo.toml) | Copyright (c) 2015 The Rust Project Developers |
| http | 1.6.0 | Alex Crichton <alex@alexcrichton.com>; Carl Lerche <me@carllerche.com>; Sean McArthur <sean@seanmonstar.com> | Copyright 2017 http-rs authors; Copyright (c) 2017 http-rs authors |
| is_terminal_polyfill | 1.70.2 | (not declared in Cargo.toml) | Copyright (c) Individual contributors |
| itoa | 1.0.19 | David Tolnay <dtolnay@gmail.com> | (no separate Copyright line in license file) |
| memchr | 2.8.4 | Andrew Gallant <jamslam@gmail.com>; bluss | Copyright (c) 2015 Andrew Gallant |
| num-conv | 0.2.2 | Jacob Pratt <jacob@jhpratt.dev> | Copyright (c) Jacob Pratt |
| once_cell_polyfill | 1.70.2 | (not declared in Cargo.toml) | Copyright (c) Individual contributors |
| powerfmt | 0.2.1 | Jacob Pratt <jacob@jhpratt.dev> | Copyright 2023 Jacob Pratt et al.; Copyright (c) 2023 Jacob Pratt et al. |
| proc-macro2 | 1.0.107 | David Tolnay <dtolnay@gmail.com>; Alex Crichton <alex@alexcrichton.com> | (no separate Copyright line in license file) |
| quote | 1.0.47 | David Tolnay <dtolnay@gmail.com> | (no separate Copyright line in license file) |
| raw-window-handle | 0.6.2 | Osspial <osspial@gmail.com> | Copyright (c) 2019 Osspial; Copyright (c) 2020 Osspial |
| serde | 1.0.230 | Erick Tryzelaar <erick.tryzelaar@gmail.com>; David Tolnay <dtolnay@gmail.com> | (no separate Copyright line in license file) |
| serde_core | 1.0.230 | Erick Tryzelaar <erick.tryzelaar@gmail.com>; David Tolnay <dtolnay@gmail.com> | (no separate Copyright line in license file) |
| serde_derive | 1.0.230 | Erick Tryzelaar <erick.tryzelaar@gmail.com>; David Tolnay <dtolnay@gmail.com> | (no separate Copyright line in license file) |
| serde_json | 1.0.157 | (not declared in Cargo.toml) | (no separate Copyright line in license file) |
| strsim | 0.11.1 | Danny Guo <danny@dannyguo.com>; maxbachmann <oss@maxbachmann.de> | Copyright (c) 2015 Danny Guo |
| syn | 2.0.119 | David Tolnay <dtolnay@gmail.com> | (no separate Copyright line in license file) |
| syn | 3.0.10 | David Tolnay <dtolnay@gmail.com> | (no separate Copyright line in license file) |
| thiserror | 2.0.24 | David Tolnay <dtolnay@gmail.com> | (no separate Copyright line in license file) |
| thiserror-impl | 2.0.24 | David Tolnay <dtolnay@gmail.com> | (no separate Copyright line in license file) |
| time | 0.3.55 | Jacob Pratt <open-source@jhpratt.dev>; Time contributors | Copyright (c) Jacob Pratt et al. |
| time-core | 0.1.9 | Jacob Pratt <open-source@jhpratt.dev>; Time contributors | Copyright (c) Jacob Pratt et al. |
| time-macros | 0.2.32 | Jacob Pratt <open-source@jhpratt.dev>; Time contributors | Copyright (c) Jacob Pratt et al. |
| unicode-ident | 1.0.27 | David Tolnay <dtolnay@gmail.com> | Copyright (c) 1991-2023 Unicode, Inc. (LICENSE-UNICODE) |
| utf8parse | 0.2.2 | Joe Wilm <joe@jwilm.com>; Christian Duerr <contact@christianduerr.com> | Copyright (c) 2016 Joe Wilm |
| version_check | 0.9.5 | Sergio Benitez <sb@sergio.bz> | Copyright (c) 2017-2018 Sergio Benitez |
| webview2-com | 0.39.1 | (not declared in Cargo.toml) | (the crate ships no license file; MIT declared in Cargo.toml) |
| webview2-com-macros | 0.8.1 | (not declared in Cargo.toml) | (the crate ships no license file; MIT declared in Cargo.toml) |
| webview2-com-sys | 0.39.1 | (not declared in Cargo.toml) | (the crate ships no license file; MIT declared in Cargo.toml) |
| windows | 0.56.0 | Microsoft | Copyright (c) Microsoft Corporation. |
| windows | 0.62.2 | (not declared in Cargo.toml) | Copyright (c) Microsoft Corporation. |
| windows-collections | 0.3.2 | (not declared in Cargo.toml) | Copyright (c) Microsoft Corporation. |
| windows-core | 0.56.0 | Microsoft | Copyright (c) Microsoft Corporation. |
| windows-core | 0.62.2 | (not declared in Cargo.toml) | Copyright (c) Microsoft Corporation. |
| windows-future | 0.3.2 | (not declared in Cargo.toml) | Copyright (c) Microsoft Corporation. |
| windows-implement | 0.56.0 | Microsoft | Copyright (c) Microsoft Corporation. |
| windows-implement | 0.60.2 | (not declared in Cargo.toml) | Copyright (c) Microsoft Corporation. |
| windows-interface | 0.56.0 | Microsoft | Copyright (c) Microsoft Corporation. |
| windows-interface | 0.59.3 | (not declared in Cargo.toml) | Copyright (c) Microsoft Corporation. |
| windows-link | 0.101.0 | (not declared in Cargo.toml) | Copyright (c) Microsoft Corporation. |
| windows-link | 0.2.1 | (not declared in Cargo.toml) | Copyright (c) Microsoft Corporation. |
| windows-numerics | 0.3.1 | (not declared in Cargo.toml) | Copyright (c) Microsoft Corporation. |
| windows-result | 0.1.2 | Microsoft | Copyright (c) Microsoft Corporation. |
| windows-result | 0.4.1 | (not declared in Cargo.toml) | Copyright (c) Microsoft Corporation. |
| windows-strings | 0.5.1 | (not declared in Cargo.toml) | Copyright (c) Microsoft Corporation. |
| windows-sys | 0.101.0 | (not declared in Cargo.toml) | Copyright (c) Microsoft Corporation. |
| windows-targets | 0.52.6 | Microsoft | Copyright (c) Microsoft Corporation. |
| windows-threading | 0.2.1 | (not declared in Cargo.toml) | Copyright (c) Microsoft Corporation. |
| windows-version | 0.1.7 | (not declared in Cargo.toml) | Copyright (c) Microsoft Corporation. |
| windows_x86_64_msvc | 0.52.6 | Microsoft | Copyright (c) Microsoft Corporation. |
| wry | 0.58.2 | Tauri Programme within The Commons Conservancy | Copyright (c) 2020-2023 Ngo Iok Ui & Tauri Programme within The Commons Conservancy |
| zmij | 1.0.23 | David Tolnay <dtolnay@gmail.com> | (no separate Copyright line in license file) |

## 6. Third-party trademarks

DJI, DJI Mic, DJI Mic Mini, and Skydive are trademarks of their respective owners. Skydive is an OpenAI product; this project is an unofficial, independent integration and is not affiliated with or endorsed by DJI or OpenAI.
