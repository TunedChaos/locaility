# Third-Party Software Notices

`SPDX-License-Identifier: Apache-2.0`

This file lists third-party open-source software libraries compiled or bundled into prebuilt **LocAIlity** binaries (`locaility-gateway` and its embedded static Dashboard frontend). It is generated deterministically by `cargo xtask notices` and verified in CI.

- For external datasets, intelligence feeds, user-space coding harnesses, inference runtimes, and open-weight model family notices, see [ATTRIBUTIONS.md](ATTRIBUTIONS.md).
- For LocAIlity dual-licensing terms and warranty disclaimers, see [NOTICE](NOTICE), [LICENSE](LICENSE), [LICENSE-APACHE](LICENSE-APACHE), and [DISCLAIMER.md](DISCLAIMER.md).

## Multi-Licensing Election & Permissive Supply-Chain Policy

Every third-party dependency compiled into `locaility-gateway` is verified in CI by `cargo-deny check licenses` against a strict permissive-only allowlist (`deny.toml`). Where a dependency offers a disjunctive dual or triple license (for example `MIT OR Apache-2.0`, `Apache-2.0 OR BSL-1.0`, or `MIT OR Apache-2.0 OR LGPL-2.1-or-later`), Tuned Chaos LLC elects the permissive **MIT** or **Apache-2.0** license option.

## 1. Bundled C Libraries

| Component | Source | License | Notes |
|---|---|---|---|
| SQLite (amalgamation via `libsqlite3-sys` / `rusqlite` `bundled`) | [https://sqlite.org](https://sqlite.org) | Public Domain ([https://sqlite.org/copyright.html](https://sqlite.org/copyright.html)) | Dedicated to the public domain by D. Richard Hipp and contributors |

## 2. Rust Gateway Dependencies (125 Resolved Crates)

| Crate | Version | SPDX License Expression | Authors / Maintainers | Upstream Repository |
|---|---|---|---|---|
| `atomic-waker` | `1.1.2` | `Apache-2.0 OR MIT` | Stjepan Glavina, Contributors to futures-rs | [github.com/smol-rs/atomic-waker](https://github.com/smol-rs/atomic-waker) |
| `axum` | `0.8.9` | `MIT` | - | [github.com/tokio-rs/axum](https://github.com/tokio-rs/axum) |
| `axum-core` | `0.5.6` | `MIT` | - | [github.com/tokio-rs/axum](https://github.com/tokio-rs/axum) |
| `base64` | `0.22.1` | `MIT OR Apache-2.0` | Marshall Pierce | [github.com/marshallpierce/rust-base64](https://github.com/marshallpierce/rust-base64) |
| `base64ct` | `1.8.3` | `Apache-2.0 OR MIT` | RustCrypto Developers | [github.com/RustCrypto/formats](https://github.com/RustCrypto/formats) |
| `bitflags` | `2.13.2` | `MIT OR Apache-2.0` | The Rust Project Developers | [github.com/bitflags/bitflags](https://github.com/bitflags/bitflags) |
| `block-buffer` | `0.10.4` | `MIT OR Apache-2.0` | RustCrypto Developers | [github.com/RustCrypto/utils](https://github.com/RustCrypto/utils) |
| `bytes` | `1.12.2` | `MIT` | Carl Lerche, Sean McArthur | [github.com/tokio-rs/bytes](https://github.com/tokio-rs/bytes) |
| `cc` | `1.14.0` | `MIT OR Apache-2.0` | - | [github.com/rust-lang/cc-rs](https://github.com/rust-lang/cc-rs) |
| `cfg-if` | `1.0.5` | `MIT OR Apache-2.0` | Alex Crichton | [github.com/rust-lang/cfg-if](https://github.com/rust-lang/cfg-if) |
| `const-oid` | `0.9.6` | `Apache-2.0 OR MIT` | RustCrypto Developers | [github.com/RustCrypto/formats/tree/master/const-oid](https://github.com/RustCrypto/formats/tree/master/const-oid) |
| `cpufeatures` | `0.2.17` | `MIT OR Apache-2.0` | RustCrypto Developers | [github.com/RustCrypto/utils](https://github.com/RustCrypto/utils) |
| `crypto-common` | `0.1.7` | `MIT OR Apache-2.0` | RustCrypto Developers | [github.com/RustCrypto/traits](https://github.com/RustCrypto/traits) |
| `curve25519-dalek` | `4.1.4` | `BSD-3-Clause` | Isis Lovecruft, Henry de Valence | [github.com/dalek-cryptography/curve25519-dalek/tree/main/curve25519-dalek](https://github.com/dalek-cryptography/curve25519-dalek/tree/main/curve25519-dalek) |
| `curve25519-dalek-derive` | `0.1.1` | `MIT/Apache-2.0` | - | [github.com/dalek-cryptography/curve25519-dalek](https://github.com/dalek-cryptography/curve25519-dalek) |
| `data-encoding` | `2.11.1` | `MIT` | - | [github.com/ia0/data-encoding](https://github.com/ia0/data-encoding) |
| `der` | `0.7.10` | `Apache-2.0 OR MIT` | RustCrypto Developers | [github.com/RustCrypto/formats/tree/master/der](https://github.com/RustCrypto/formats/tree/master/der) |
| `digest` | `0.10.7` | `MIT OR Apache-2.0` | RustCrypto Developers | [github.com/RustCrypto/traits](https://github.com/RustCrypto/traits) |
| `ed25519` | `2.2.3` | `Apache-2.0 OR MIT` | RustCrypto Developers | [github.com/RustCrypto/signatures/tree/master/ed25519](https://github.com/RustCrypto/signatures/tree/master/ed25519) |
| `ed25519-dalek` | `2.2.0` | `BSD-3-Clause` | isis lovecruft, Tony Arcieri, Michael Rosenberg | [github.com/dalek-cryptography/curve25519-dalek/tree/main/ed25519-dalek](https://github.com/dalek-cryptography/curve25519-dalek/tree/main/ed25519-dalek) |
| `equivalent` | `1.0.3` | `Apache-2.0 OR MIT` | - | [github.com/indexmap-rs/equivalent](https://github.com/indexmap-rs/equivalent) |
| `errno` | `0.3.15` | `MIT OR Apache-2.0` | Chris Wong, Dan Gohman | [github.com/lambda-fairy/rust-errno](https://github.com/lambda-fairy/rust-errno) |
| `fallible-iterator` | `0.3.0` | `MIT/Apache-2.0` | Steven Fackler | [github.com/sfackler/rust-fallible-iterator](https://github.com/sfackler/rust-fallible-iterator) |
| `fallible-streaming-iterator` | `0.1.9` | `MIT/Apache-2.0` | Steven Fackler | [github.com/sfackler/fallible-streaming-iterator](https://github.com/sfackler/fallible-streaming-iterator) |
| `fiat-crypto` | `0.2.9` | `MIT OR Apache-2.0 OR BSD-1-Clause` | Fiat Crypto library authors | [github.com/mit-plv/fiat-crypto](https://github.com/mit-plv/fiat-crypto) |
| `find-msvc-tools` | `0.1.18` | `MIT OR Apache-2.0` | - | [github.com/rust-lang/cc-rs](https://github.com/rust-lang/cc-rs) |
| `foldhash` | `0.2.0` | `Zlib` | Orson Peters | [github.com/orlp/foldhash](https://github.com/orlp/foldhash) |
| `form_urlencoded` | `1.2.3` | `MIT OR Apache-2.0` | The rust-url developers | [github.com/servo/rust-url](https://github.com/servo/rust-url) |
| `futures-channel` | `0.3.34` | `MIT OR Apache-2.0` | - | [github.com/rust-lang/futures-rs](https://github.com/rust-lang/futures-rs) |
| `futures-core` | `0.3.34` | `MIT OR Apache-2.0` | - | [github.com/rust-lang/futures-rs](https://github.com/rust-lang/futures-rs) |
| `futures-sink` | `0.3.34` | `MIT OR Apache-2.0` | - | [github.com/rust-lang/futures-rs](https://github.com/rust-lang/futures-rs) |
| `futures-task` | `0.3.34` | `MIT OR Apache-2.0` | - | [github.com/rust-lang/futures-rs](https://github.com/rust-lang/futures-rs) |
| `futures-util` | `0.3.34` | `MIT OR Apache-2.0` | - | [github.com/rust-lang/futures-rs](https://github.com/rust-lang/futures-rs) |
| `generic-array` | `0.14.7` | `MIT` | Bartłomiej Kamiński, Aaron Trent | [github.com/fizyk20/generic-array.git](https://github.com/fizyk20/generic-array.git) |
| `getrandom` | `0.2.17` | `MIT OR Apache-2.0` | The Rand Project Developers | [github.com/rust-random/getrandom](https://github.com/rust-random/getrandom) |
| `getrandom` | `0.3.4` | `MIT OR Apache-2.0` | The Rand Project Developers | [github.com/rust-random/getrandom](https://github.com/rust-random/getrandom) |
| `hashbrown` | `0.17.2` | `MIT OR Apache-2.0` | - | [github.com/rust-lang/hashbrown](https://github.com/rust-lang/hashbrown) |
| `hashlink` | `0.12.2` | `MIT OR Apache-2.0` | - | [github.com/djc/hashlink](https://github.com/djc/hashlink) |
| `http` | `1.6.0` | `MIT OR Apache-2.0` | Alex Crichton, Carl Lerche, Sean McArthur | [github.com/hyperium/http](https://github.com/hyperium/http) |
| `http-body` | `1.1.0` | `MIT` | Carl Lerche, Lucio Franco, Sean McArthur | [github.com/hyperium/http-body](https://github.com/hyperium/http-body) |
| `http-body-util` | `0.1.5` | `MIT` | Carl Lerche, Lucio Franco, Sean McArthur | [github.com/hyperium/http-body](https://github.com/hyperium/http-body) |
| `httparse` | `1.10.1` | `MIT OR Apache-2.0` | Sean McArthur | [github.com/seanmonstar/httparse](https://github.com/seanmonstar/httparse) |
| `httpdate` | `1.0.3` | `MIT OR Apache-2.0` | Pyfisch | [github.com/pyfisch/httpdate](https://github.com/pyfisch/httpdate) |
| `hyper` | `1.13.0` | `MIT` | Sean McArthur | [github.com/hyperium/hyper](https://github.com/hyperium/hyper) |
| `hyper-util` | `0.1.21` | `MIT` | Sean McArthur | [github.com/hyperium/hyper-util](https://github.com/hyperium/hyper-util) |
| `indexmap` | `2.15.0` | `Apache-2.0 OR MIT` | - | [github.com/indexmap-rs/indexmap](https://github.com/indexmap-rs/indexmap) |
| `itoa` | `1.0.19` | `MIT OR Apache-2.0` | David Tolnay | [github.com/dtolnay/itoa](https://github.com/dtolnay/itoa) |
| `libc` | `0.2.191` | `MIT OR Apache-2.0` | - | [github.com/rust-lang/libc](https://github.com/rust-lang/libc) |
| `libsqlite3-sys` | `0.40.0` | `MIT` | The rusqlite developers | [github.com/rusqlite/rusqlite](https://github.com/rusqlite/rusqlite) |
| `log` | `0.4.35` | `MIT OR Apache-2.0` | The Rust Project Developers | [github.com/rust-lang/log](https://github.com/rust-lang/log) |
| `matchit` | `0.8.4` | `MIT AND BSD-3-Clause` | Ibraheem Ahmed | [github.com/ibraheemdev/matchit](https://github.com/ibraheemdev/matchit) |
| `memchr` | `2.8.4` | `Unlicense OR MIT` | Andrew Gallant, bluss | [github.com/BurntSushi/memchr](https://github.com/BurntSushi/memchr) |
| `mime` | `0.3.18` | `MIT OR Apache-2.0` | Sean McArthur | [github.com/hyperium/mime](https://github.com/hyperium/mime) |
| `mio` | `1.2.5` | `MIT` | Carl Lerche, Thomas de Zeeuw, Tokio Contributors | [github.com/tokio-rs/mio](https://github.com/tokio-rs/mio) |
| `percent-encoding` | `2.3.2` | `MIT OR Apache-2.0` | The rust-url developers | [github.com/servo/rust-url/](https://github.com/servo/rust-url/) |
| `pin-project-lite` | `0.2.19` | `Apache-2.0 OR MIT` | - | [github.com/taiki-e/pin-project-lite](https://github.com/taiki-e/pin-project-lite) |
| `pkcs8` | `0.10.2` | `Apache-2.0 OR MIT` | RustCrypto Developers | [github.com/RustCrypto/formats/tree/master/pkcs8](https://github.com/RustCrypto/formats/tree/master/pkcs8) |
| `pkg-config` | `0.3.34` | `MIT OR Apache-2.0` | Alex Crichton | [github.com/rust-lang/pkg-config-rs](https://github.com/rust-lang/pkg-config-rs) |
| `ppv-lite86` | `0.2.21` | `MIT OR Apache-2.0` | The CryptoCorrosion Contributors | [github.com/cryptocorrosion/cryptocorrosion](https://github.com/cryptocorrosion/cryptocorrosion) |
| `proc-macro2` | `1.0.107` | `MIT OR Apache-2.0` | David Tolnay, Alex Crichton | [github.com/dtolnay/proc-macro2](https://github.com/dtolnay/proc-macro2) |
| `quote` | `1.0.47` | `MIT OR Apache-2.0` | David Tolnay | [github.com/dtolnay/quote](https://github.com/dtolnay/quote) |
| `r-efi` | `5.3.0` | `MIT OR Apache-2.0 OR LGPL-2.1-or-later` | - | [github.com/r-efi/r-efi](https://github.com/r-efi/r-efi) |
| `rand` | `0.9.5` | `MIT OR Apache-2.0` | The Rand Project Developers, The Rust Project Developers | [github.com/rust-random/rand](https://github.com/rust-random/rand) |
| `rand_chacha` | `0.9.0` | `MIT OR Apache-2.0` | The Rand Project Developers, The Rust Project Developers, The CryptoCorrosion Contributors | [github.com/rust-random/rand](https://github.com/rust-random/rand) |
| `rand_core` | `0.6.4` | `MIT OR Apache-2.0` | The Rand Project Developers, The Rust Project Developers | [github.com/rust-random/rand](https://github.com/rust-random/rand) |
| `rand_core` | `0.9.5` | `MIT OR Apache-2.0` | The Rand Project Developers, The Rust Project Developers | [github.com/rust-random/rand](https://github.com/rust-random/rand) |
| `rsqlite-vfs` | `0.2.0` | `MIT` | - | [github.com/Spxg/sqlite-wasm-rs](https://github.com/Spxg/sqlite-wasm-rs) |
| `rusqlite` | `0.43.0` | `MIT` | The rusqlite developers | [github.com/rusqlite/rusqlite](https://github.com/rusqlite/rusqlite) |
| `rustc_version` | `0.4.1` | `MIT OR Apache-2.0` | - | [github.com/djc/rustc-version-rs](https://github.com/djc/rustc-version-rs) |
| `ryu` | `1.0.23` | `Apache-2.0 OR BSL-1.0` | David Tolnay | [github.com/dtolnay/ryu](https://github.com/dtolnay/ryu) |
| `semver` | `1.0.28` | `MIT OR Apache-2.0` | David Tolnay | [github.com/dtolnay/semver](https://github.com/dtolnay/semver) |
| `serde` | `1.0.230` | `MIT OR Apache-2.0` | Erick Tryzelaar, David Tolnay | [github.com/serde-rs/serde](https://github.com/serde-rs/serde) |
| `serde_core` | `1.0.230` | `MIT OR Apache-2.0` | Erick Tryzelaar, David Tolnay | [github.com/serde-rs/serde](https://github.com/serde-rs/serde) |
| `serde_derive` | `1.0.230` | `MIT OR Apache-2.0` | Erick Tryzelaar, David Tolnay | [github.com/serde-rs/serde](https://github.com/serde-rs/serde) |
| `serde_json` | `1.0.157` | `MIT OR Apache-2.0` | - | [github.com/serde-rs/json](https://github.com/serde-rs/json) |
| `serde_path_to_error` | `0.1.20` | `MIT OR Apache-2.0` | David Tolnay | [github.com/dtolnay/path-to-error](https://github.com/dtolnay/path-to-error) |
| `serde_spanned` | `1.1.3` | `MIT OR Apache-2.0` | - | [github.com/toml-rs/toml](https://github.com/toml-rs/toml) |
| `serde_urlencoded` | `0.7.1` | `MIT/Apache-2.0` | Anthony Ramine | [github.com/nox/serde_urlencoded](https://github.com/nox/serde_urlencoded) |
| `sha1` | `0.10.7` | `MIT OR Apache-2.0` | RustCrypto Developers | [github.com/RustCrypto/hashes](https://github.com/RustCrypto/hashes) |
| `sha2` | `0.10.9` | `MIT OR Apache-2.0` | RustCrypto Developers | [github.com/RustCrypto/hashes](https://github.com/RustCrypto/hashes) |
| `shlex` | `2.0.1` | `MIT OR Apache-2.0` | comex, Fenhl, Adrian Taylor et al. | [github.com/comex/rust-shlex](https://github.com/comex/rust-shlex) |
| `signal-hook-registry` | `1.4.9` | `MIT OR Apache-2.0` | Michal 'vorner' Vaner, Masaki Hara | [github.com/vorner/signal-hook](https://github.com/vorner/signal-hook) |
| `signature` | `2.2.0` | `Apache-2.0 OR MIT` | RustCrypto Developers | [github.com/RustCrypto/traits/tree/master/signature](https://github.com/RustCrypto/traits/tree/master/signature) |
| `slab` | `0.4.12` | `MIT` | Carl Lerche | [github.com/tokio-rs/slab](https://github.com/tokio-rs/slab) |
| `smallvec` | `1.16.6` | `MIT OR Apache-2.0` | The Servo Project Developers | [github.com/smallvec/smallvec](https://github.com/smallvec/smallvec) |
| `socket2` | `0.6.5` | `MIT OR Apache-2.0` | Alex Crichton, Thomas de Zeeuw | [github.com/rust-lang/socket2](https://github.com/rust-lang/socket2) |
| `spki` | `0.7.3` | `Apache-2.0 OR MIT` | RustCrypto Developers | [github.com/RustCrypto/formats/tree/master/spki](https://github.com/RustCrypto/formats/tree/master/spki) |
| `sqlite-wasm-rs` | `0.6.3` | `MIT` | Spxg | [github.com/Spxg/sqlite-wasm-rs](https://github.com/Spxg/sqlite-wasm-rs) |
| `subtle` | `2.6.1` | `BSD-3-Clause` | Isis Lovecruft, Henry de Valence | [github.com/dalek-cryptography/subtle](https://github.com/dalek-cryptography/subtle) |
| `syn` | `2.0.119` | `MIT OR Apache-2.0` | David Tolnay | [github.com/dtolnay/syn](https://github.com/dtolnay/syn) |
| `syn` | `3.0.10` | `MIT OR Apache-2.0` | David Tolnay | [github.com/dtolnay/syn](https://github.com/dtolnay/syn) |
| `sync_wrapper` | `1.0.3` | `Apache-2.0` | Actyx AG | [github.com/Actyx/sync_wrapper](https://github.com/Actyx/sync_wrapper) |
| `thiserror` | `2.0.21` | `MIT OR Apache-2.0` | David Tolnay | [github.com/dtolnay/thiserror](https://github.com/dtolnay/thiserror) |
| `thiserror-impl` | `2.0.21` | `MIT OR Apache-2.0` | David Tolnay | [github.com/dtolnay/thiserror](https://github.com/dtolnay/thiserror) |
| `tokio` | `1.54.1` | `MIT` | Tokio Contributors | [github.com/tokio-rs/tokio](https://github.com/tokio-rs/tokio) |
| `tokio-macros` | `2.7.2` | `MIT` | Tokio Contributors | [github.com/tokio-rs/tokio](https://github.com/tokio-rs/tokio) |
| `tokio-tungstenite` | `0.29.0` | `MIT` | Daniel Abramov, Alexey Galakhov | [github.com/snapview/tokio-tungstenite](https://github.com/snapview/tokio-tungstenite) |
| `toml` | `1.2.3+spec-1.1.0` | `MIT OR Apache-2.0` | - | [github.com/toml-rs/toml](https://github.com/toml-rs/toml) |
| `toml_datetime` | `1.1.3+spec-1.1.0` | `MIT OR Apache-2.0` | - | [github.com/toml-rs/toml](https://github.com/toml-rs/toml) |
| `toml_parser` | `1.1.7+spec-1.1.0` | `MIT OR Apache-2.0` | - | [github.com/toml-rs/toml](https://github.com/toml-rs/toml) |
| `toml_writer` | `1.2.0+spec-1.1.0` | `MIT OR Apache-2.0` | - | [github.com/toml-rs/toml](https://github.com/toml-rs/toml) |
| `tower` | `0.5.3` | `MIT` | Tower Maintainers | [github.com/tower-rs/tower](https://github.com/tower-rs/tower) |
| `tower-layer` | `0.3.3` | `MIT` | Tower Maintainers | [github.com/tower-rs/tower](https://github.com/tower-rs/tower) |
| `tower-service` | `0.3.3` | `MIT` | Tower Maintainers | [github.com/tower-rs/tower](https://github.com/tower-rs/tower) |
| `tracing` | `0.1.44` | `MIT` | Eliza Weisman, Tokio Contributors | [github.com/tokio-rs/tracing](https://github.com/tokio-rs/tracing) |
| `tracing-core` | `0.1.37` | `MIT` | Tokio Contributors | [github.com/tokio-rs/tracing](https://github.com/tokio-rs/tracing) |
| `try-lock` | `0.2.5` | `MIT` | Sean McArthur | [github.com/seanmonstar/try-lock](https://github.com/seanmonstar/try-lock) |
| `tungstenite` | `0.29.0` | `MIT OR Apache-2.0` | Alexey Galakhov, Daniel Abramov | [github.com/snapview/tungstenite-rs](https://github.com/snapview/tungstenite-rs) |
| `typenum` | `1.20.1` | `MIT OR Apache-2.0` | - | [github.com/paholg/typenum](https://github.com/paholg/typenum) |
| `unicode-ident` | `1.0.27` | `(MIT OR Apache-2.0) AND Unicode-3.0` | David Tolnay | [github.com/dtolnay/unicode-ident](https://github.com/dtolnay/unicode-ident) |
| `vcpkg` | `0.2.15` | `MIT/Apache-2.0` | Jim McGrath | [github.com/mcgoo/vcpkg-rs](https://github.com/mcgoo/vcpkg-rs) |
| `version_check` | `0.9.5` | `MIT/Apache-2.0` | Sergio Benitez | [github.com/SergioBenitez/version_check](https://github.com/SergioBenitez/version_check) |
| `want` | `0.3.2` | `MIT` | Sean McArthur | [github.com/seanmonstar/want](https://github.com/seanmonstar/want) |
| `wasi` | `0.11.1+wasi-snapshot-preview1` | `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` | The Cranelift Project Developers | [github.com/bytecodealliance/wasi](https://github.com/bytecodealliance/wasi) |
| `wasip2` | `1.0.4+wasi-0.2.12` | `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` | - | [github.com/bytecodealliance/wasi-rs](https://github.com/bytecodealliance/wasi-rs) |
| `windows-link` | `0.2.1` | `MIT OR Apache-2.0` | - | [github.com/microsoft/windows-rs](https://github.com/microsoft/windows-rs) |
| `windows-sys` | `0.61.2` | `MIT OR Apache-2.0` | - | [github.com/microsoft/windows-rs](https://github.com/microsoft/windows-rs) |
| `winnow` | `1.0.5` | `MIT` | - | [github.com/winnow-rs/winnow](https://github.com/winnow-rs/winnow) |
| `wit-bindgen` | `0.57.1` | `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` | Alex Crichton | [github.com/bytecodealliance/wit-bindgen](https://github.com/bytecodealliance/wit-bindgen) |
| `x25519-dalek` | `2.0.1` | `BSD-3-Clause` | Isis Lovecruft, DebugSteven, Henry de Valence | [github.com/dalek-cryptography/curve25519-dalek/tree/main/x25519-dalek](https://github.com/dalek-cryptography/curve25519-dalek/tree/main/x25519-dalek) |
| `zerocopy` | `0.8.66` | `BSD-2-Clause OR Apache-2.0 OR MIT` | - | [github.com/google/zerocopy](https://github.com/google/zerocopy) |
| `zerocopy-derive` | `0.8.66` | `BSD-2-Clause OR Apache-2.0 OR MIT` | - | [github.com/google/zerocopy](https://github.com/google/zerocopy) |
| `zeroize` | `1.9.2` | `Apache-2.0 OR MIT` | The RustCrypto Project Developers | [github.com/RustCrypto/utils](https://github.com/RustCrypto/utils) |
| `zeroize_derive` | `1.5.0` | `Apache-2.0 OR MIT` | The RustCrypto Project Developers | [github.com/RustCrypto/utils](https://github.com/RustCrypto/utils) |
| `zmij` | `1.0.23` | `MIT` | David Tolnay | [github.com/dtolnay/zmij](https://github.com/dtolnay/zmij) |

## 3. Embedded Dashboard Frontend Runtime Libraries (4 Direct Runtime Packages)

The SvelteKit static bundle embedded at build time includes runtime client code and CSS styles from the following permissive packages:

| Package | Version | SPDX License | Registry |
|---|---|---|---|
| `@sveltejs/kit` | `3.7.0` | `MIT` | [npmjs.com/package/@sveltejs/kit](https://www.npmjs.com/package/@sveltejs/kit) |
| `daisyui` | `5.8.3` | `MIT` | [npmjs.com/package/daisyui](https://www.npmjs.com/package/daisyui) |
| `svelte` | `5.64.0` | `MIT` | [npmjs.com/package/svelte](https://www.npmjs.com/package/svelte) |
| `tailwindcss` | `4.3.5` | `MIT` | [npmjs.com/package/tailwindcss](https://www.npmjs.com/package/tailwindcss) |

## 4. Dashboard Build-Time Toolchain Inventory (100 Lockfile Dev Packages)

The packages below are development-time compiler, minifier, and type-checking tools from `dashboard/package-lock.json` (`devDependencies`). Build-time tools (including `MPL-2.0` CSS minifier binaries such as `lightningcss`) are invoked only during static asset compilation and are not linked into or distributed inside `locaility-gateway` binaries.

| Package | Version | SPDX License |
|---|---|---|
| `@emnapi/core` | `1.11.3` | `MIT` |
| `@emnapi/runtime` | `1.11.3` | `MIT` |
| `@emnapi/wasi-threads` | `1.2.3` | `MIT` |
| `@jridgewell/gen-mapping` | `0.3.13` | `MIT` |
| `@jridgewell/remapping` | `2.3.5` | `MIT` |
| `@jridgewell/resolve-uri` | `3.1.3` | `MIT` |
| `@jridgewell/sourcemap-codec` | `1.6.0` | `MIT` |
| `@jridgewell/trace-mapping` | `0.3.31` | `MIT` |
| `@napi-rs/wasm-runtime` | `1.2.2` | `MIT` |
| `@oxc-project/types` | `0.164.0` | `MIT` |
| `@polka/url` | `1.0.0-next.29` | `MIT` |
| `@rolldown/binding-android-arm-eabi` | `1.6.0` | `MIT` |
| `@rolldown/binding-android-arm64` | `1.6.0` | `MIT` |
| `@rolldown/binding-darwin-arm64` | `1.6.0` | `MIT` |
| `@rolldown/binding-darwin-x64` | `1.6.0` | `MIT` |
| `@rolldown/binding-freebsd-x64` | `1.6.0` | `MIT` |
| `@rolldown/binding-linux-arm-gnueabihf` | `1.6.0` | `MIT` |
| `@rolldown/binding-linux-arm64-gnu` | `1.6.0` | `MIT` |
| `@rolldown/binding-linux-arm64-musl` | `1.6.0` | `MIT` |
| `@rolldown/binding-linux-ppc64-gnu` | `1.6.0` | `MIT` |
| `@rolldown/binding-linux-s390x-gnu` | `1.6.0` | `MIT` |
| `@rolldown/binding-linux-x64-gnu` | `1.6.0` | `MIT` |
| `@rolldown/binding-linux-x64-musl` | `1.6.0` | `MIT` |
| `@rolldown/binding-openharmony-arm64` | `1.6.0` | `MIT` |
| `@rolldown/binding-wasm32-wasi` | `1.6.0` | `MIT` |
| `@rolldown/binding-win32-arm64-msvc` | `1.6.0` | `MIT` |
| `@rolldown/binding-win32-x64-msvc` | `1.6.0` | `MIT` |
| `@rolldown/pluginutils` | `1.1.2` | `MIT` |
| `@standard-schema/spec` | `1.1.0` | `MIT` |
| `@sveltejs/acorn-typescript` | `1.0.13` | `MIT` |
| `@sveltejs/adapter-static` | `4.0.2` | `MIT` |
| `@sveltejs/load-config` | `0.2.4` | `MIT` |
| `@sveltejs/vite-plugin-svelte` | `7.4.0` | `MIT` |
| `@tailwindcss/node` | `4.3.5` | `MIT` |
| `@tailwindcss/oxide` | `4.3.5` | `MIT` |
| `@tailwindcss/oxide-android-arm64` | `4.3.5` | `MIT` |
| `@tailwindcss/oxide-darwin-arm64` | `4.3.5` | `MIT` |
| `@tailwindcss/oxide-darwin-x64` | `4.3.5` | `MIT` |
| `@tailwindcss/oxide-freebsd-x64` | `4.3.5` | `MIT` |
| `@tailwindcss/oxide-linux-arm-gnueabihf` | `4.3.5` | `MIT` |
| `@tailwindcss/oxide-linux-arm64-gnu` | `4.3.5` | `MIT` |
| `@tailwindcss/oxide-linux-arm64-musl` | `4.3.5` | `MIT` |
| `@tailwindcss/oxide-linux-x64-gnu` | `4.3.5` | `MIT` |
| `@tailwindcss/oxide-linux-x64-musl` | `4.3.5` | `MIT` |
| `@tailwindcss/oxide-wasm32-wasi` | `4.3.5` | `MIT` |
| `@tailwindcss/oxide-win32-arm64-msvc` | `4.3.5` | `MIT` |
| `@tailwindcss/oxide-win32-x64-msvc` | `4.3.5` | `MIT` |
| `@tailwindcss/vite` | `4.3.5` | `MIT` |
| `@tybys/wasm-util` | `0.10.3` | `MIT` |
| `@types/estree` | `1.0.11` | `MIT` |
| `acorn` | `8.19.2` | `MIT` |
| `chokidar` | `4.0.3` | `MIT` |
| `cookie` | `2.0.2` | `MIT` |
| `detect-libc` | `2.1.2` | `Apache-2.0` |
| `devalue` | `6.0.4` | `MIT` |
| `enhanced-resolve` | `5.27.3` | `MIT` |
| `esm-env` | `1.2.2` | `MIT` |
| `esrap` | `2.4.2` | `MIT` |
| `fdir` | `6.5.0` | `MIT` |
| `fsevents` | `2.3.3` | `MIT` |
| `graceful-fs` | `4.2.12` | `BlueOak-1.0.0` |
| `is-reference` | `3.0.3` | `MIT` |
| `jiti` | `2.7.0` | `MIT` |
| `lightningcss` | `1.33.0` | `MPL-2.0` |
| `lightningcss-android-arm64` | `1.33.0` | `MPL-2.0` |
| `lightningcss-darwin-arm64` | `1.33.0` | `MPL-2.0` |
| `lightningcss-darwin-x64` | `1.33.0` | `MPL-2.0` |
| `lightningcss-freebsd-x64` | `1.33.0` | `MPL-2.0` |
| `lightningcss-linux-arm-gnueabihf` | `1.33.0` | `MPL-2.0` |
| `lightningcss-linux-arm64-gnu` | `1.33.0` | `MPL-2.0` |
| `lightningcss-linux-arm64-musl` | `1.33.0` | `MPL-2.0` |
| `lightningcss-linux-x64-gnu` | `1.33.0` | `MPL-2.0` |
| `lightningcss-linux-x64-musl` | `1.33.0` | `MPL-2.0` |
| `lightningcss-win32-arm64-msvc` | `1.33.0` | `MPL-2.0` |
| `lightningcss-win32-x64-msvc` | `1.33.0` | `MPL-2.0` |
| `locate-character` | `3.0.0` | `MIT` |
| `magic-string` | `0.30.21` | `MIT` |
| `magic-string` | `1.5.4` | `MIT` |
| `mri` | `1.2.0` | `MIT` |
| `mrmime` | `2.0.1` | `MIT` |
| `nanoid` | `3.3.20` | `MIT` |
| `napi-windows-process-start-time` | `0.1.0` | `MIT` |
| `obug` | `3.0.0` | `MIT` |
| `picocolors` | `1.1.1` | `ISC` |
| `picomatch` | `4.0.7` | `MIT` |
| `postcss` | `8.5.35` | `MIT` |
| `readdirp` | `4.1.2` | `MIT` |
| `rolldown` | `1.6.0` | `MIT` |
| `sade` | `1.8.1` | `MIT` |
| `sirv` | `3.0.2` | `MIT` |
| `source-map-js` | `1.3.0` | `BSD-3-Clause` |
| `svelte-check` | `4.8.2` | `MIT` |
| `tapable` | `2.3.6` | `MIT` |
| `tinyglobby` | `0.2.17` | `MIT` |
| `totalist` | `3.0.1` | `MIT` |
| `tslib` | `2.8.1` | `0BSD` |
| `typescript` | `6.0.3` | `Apache-2.0` |
| `vite` | `8.4.6` | `MIT` |
| `vitefu` | `1.1.4` | `MIT` |
| `zimmerframe` | `1.1.5` | `MIT` |

## 5. Offline Permissive License Texts & References

- **Apache-2.0 / Apache-2.0 WITH LLVM-exception:** Full text is bundled offline in [LICENSE-APACHE](LICENSE-APACHE) ([LLVM-exception](https://spdx.org/licenses/LLVM-exception.html)).
- **0BSD (Zero-Clause BSD, build-time lockfile only):** Public-equivalent permissive grant requiring zero notice reproduction ([https://spdx.org/licenses/0BSD.html](https://spdx.org/licenses/0BSD.html)).

### MIT

```text
Permission is hereby granted, free of charge, to any
person obtaining a copy of this software and associated
documentation files (the "Software"), to deal in the
Software without restriction, including without
limitation the rights to use, copy, modify, merge,
publish, distribute, sublicense, and/or sell copies of
the Software, and to permit persons to whom the Software
is furnished to do so, subject to the following
conditions:

The above copyright notice and this permission notice
shall be included in all copies or substantial portions
of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF
ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED
TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A
PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT
SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY
CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION
OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR
IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
DEALINGS IN THE SOFTWARE.
```

### BSD-2-Clause

```text
Copyright (c) respective crate and package authors listed in Sections 2-4.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are
met:

   * Redistributions of source code must retain the above copyright
notice, this list of conditions and the following disclaimer.
   * Redistributions in binary form must reproduce the above
Copyright (c) respective crate and package authors listed in Sections 2-4.
in the documentation and/or other materials provided with the
distribution.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
"AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT
LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

### BSD-3-Clause

```text
Copyright (c) respective crate and package authors listed in Sections 2-4.
Copyright (c) respective crate and package authors listed in Sections 2-4.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are
met:

1. Redistributions of source code must retain the above copyright
notice, this list of conditions and the following disclaimer.

2. Redistributions in binary form must reproduce the above copyright
notice, this list of conditions and the following disclaimer in the
documentation and/or other materials provided with the distribution.

3. Neither the name of the copyright holder nor the names of its
contributors may be used to endorse or promote products derived from
this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS
IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED
TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A
PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED
TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR
PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF
LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

### ISC

```text
ISC License

Copyright (c) respective crate and package authors listed in Sections 2-4.

Permission to use, copy, modify, and/or distribute this software for any
purpose with or without fee is hereby granted, provided that the above
Copyright (c) respective crate and package authors listed in Sections 2-4.

THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.
```

### Zlib

```text
Copyright (c) respective crate and package authors listed in Sections 2-4.

This software is provided 'as-is', without any express or implied warranty. In
no event will the authors be held liable for any damages arising from the use of
this software.

Permission is granted to anyone to use this software for any purpose, including
commercial applications, and to alter it and redistribute it freely, subject to
the following restrictions:

1. The origin of this software must not be misrepresented; you must not claim
    that you wrote the original software. If you use this software in a product,
    an acknowledgment in the product documentation would be appreciated but is
    not required.

2. Altered source versions must be plainly marked as such, and must not be
    misrepresented as being the original software.

3. This notice may not be removed or altered from any source distribution.
```

### Unicode-3.0

```text
UNICODE LICENSE V3

COPYRIGHT AND PERMISSION NOTICE

Copyright © 1991-2023 Unicode, Inc.

NOTICE TO USER: Carefully read the following legal agreement. BY
DOWNLOADING, INSTALLING, COPYING OR OTHERWISE USING DATA FILES, AND/OR
SOFTWARE, YOU UNEQUIVOCALLY ACCEPT, AND AGREE TO BE BOUND BY, ALL OF THE
TERMS AND CONDITIONS OF THIS AGREEMENT. IF YOU DO NOT AGREE, DO NOT
DOWNLOAD, INSTALL, COPY, DISTRIBUTE OR USE THE DATA FILES OR SOFTWARE.

Permission is hereby granted, free of charge, to any person obtaining a
copy of data files and any associated documentation (the "Data Files") or
software and any associated documentation (the "Software") to deal in the
Data Files or Software without restriction, including without limitation
the rights to use, copy, modify, merge, publish, distribute, and/or sell
copies of the Data Files or Software, and to permit persons to whom the
Data Files or Software are furnished to do so, provided that either (a)
this copyright and permission notice appear with all copies of the Data
Files or Software, or (b) this copyright and permission notice appear in
associated Documentation.

THE DATA FILES AND SOFTWARE ARE PROVIDED "AS IS", WITHOUT WARRANTY OF ANY
KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT OF
THIRD PARTY RIGHTS.

IN NO EVENT SHALL THE COPYRIGHT HOLDER OR HOLDERS INCLUDED IN THIS NOTICE
BE LIABLE FOR ANY CLAIM, OR ANY SPECIAL INDIRECT OR CONSEQUENTIAL DAMAGES,
OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS,
WHETHER IN AN ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION,
ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THE DATA
FILES OR SOFTWARE.

Except as contained in this notice, the name of a copyright holder shall
not be used in advertising or otherwise to promote the sale, use or other
dealings in these Data Files or Software without prior written
authorization of the copyright holder.
```

### BSL-1.0

```text
Boost Software License - Version 1.0 - August 17th, 2003

Permission is hereby granted, free of charge, to any person or organization obtaining a copy of the software and accompanying documentation covered by this license (the "Software") to use, reproduce, display, distribute, execute, and transmit the Software, and to prepare derivative works of the Software, and to permit third-parties to whom the Software is furnished to do so, all subject to the following:

The copyright notices in the Software and this entire statement, including the above license grant, this restriction and the following disclaimer, must be included in all copies of the Software, in whole or in part, and all derivative works of the Software, unless such copies or derivative works are solely in the form of machine-executable object code generated by a source language processor.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE, TITLE AND NON-INFRINGEMENT. IN NO EVENT SHALL THE COPYRIGHT HOLDERS OR ANYONE DISTRIBUTING THE SOFTWARE BE LIABLE FOR ANY DAMAGES OR OTHER LIABILITY, WHETHER IN CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
```

### Unlicense

```text
This is free and unencumbered software released into the public domain.

Anyone is free to copy, modify, publish, use, compile, sell, or distribute this software, either in source code form or as a compiled binary, for any purpose, commercial or non-commercial, and by any means.

In jurisdictions that recognize copyright laws, the author or authors of this software dedicate any and all copyright interest in the software to the public domain. We make this dedication for the benefit of the public at large and to the detriment of our heirs and
successors. We intend this dedication to be an overt act of relinquishment in perpetuity of all present and future rights to this software under copyright law.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.

For more information, please refer to <http://unlicense.org/>
```
