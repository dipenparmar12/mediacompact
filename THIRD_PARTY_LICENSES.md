# Third-party licenses

MediaCompact is released under the MIT license (see LICENSE). It statically links the Rust crates
below. The table is generated from `Cargo.lock` by `scripts/licenses.ps1`; each crate's license
text is in its own repository and in the crate archive downloaded by Cargo.

Native code compiled into the program:

- **libjpeg / MozJPEG** (via `mozjpeg-sys`): IJG, BSD-3-Clause and Zlib licenses.
- **libwebp** (via `libwebp-sys`): BSD-3-Clause.
- **libdeflate** (via `libdeflate-sys`, used by oxipng): MIT.
- **BLAKE3** (Rust implementation with C SIMD kernels): CC0-1.0 OR Apache-2.0.

No third-party code is downloaded at run time. Several licenses (MIT, BSD, Apache-2.0, IJG) require
that this notice accompany binary distributions; it ships with every release.

| Crate | License (SPDX) | Repository |
|---|---|---|
| adler2 v2.0.1 | 0BSD OR MIT OR Apache-2.0 | https://github.com/oyvindln/adler2 |
| anstyle v1.0.15 | MIT OR Apache-2.0 | https://github.com/rust-cli/anstyle.git |
| arrayvec v0.7.9 | MIT OR Apache-2.0 | https://github.com/bluss/arrayvec |
| bitflags v2.13.2 | MIT OR Apache-2.0 | https://github.com/bitflags/bitflags |
| blake3 v1.8.9 | CC0-1.0 OR Apache-2.0 OR Apache-2.0 WITH LLVM-exception | https://github.com/BLAKE3-team/BLAKE3 |
| bytemuck v1.25.2 | Zlib OR Apache-2.0 OR MIT | https://github.com/Lokathor/bytemuck |
| byteorder-lite v0.1.0 | Unlicense OR MIT | https://github.com/image-rs/byteorder-lite |
| cfg-if v1.0.5 | MIT OR Apache-2.0 | https://github.com/rust-lang/cfg-if |
| clap v4.6.10 | MIT OR Apache-2.0 | https://github.com/clap-rs/clap |
| clap_builder v4.6.10 | MIT OR Apache-2.0 | https://github.com/clap-rs/clap |
| clap_derive v4.6.9 | MIT OR Apache-2.0 | https://github.com/clap-rs/clap |
| clap_lex v1.1.2 | MIT OR Apache-2.0 | https://github.com/clap-rs/clap |
| constant_time_eq v0.6.2 | CC0-1.0 OR MIT-0 OR Apache-2.0 | https://codeberg.org/cesarb/constant_time_eq |
| cpufeatures v0.3.2 | MIT OR Apache-2.0 | https://github.com/RustCrypto/utils |
| crc32fast v1.5.6 | MIT OR Apache-2.0 | https://github.com/srijs/rust-crc32fast |
| equivalent v1.0.3 | Apache-2.0 OR MIT | https://github.com/indexmap-rs/equivalent |
| fdeflate v0.3.7 | MIT OR Apache-2.0 | https://github.com/image-rs/fdeflate |
| flate2 v1.1.11 | MIT OR Apache-2.0 | https://github.com/rust-lang/flate2-rs |
| hashbrown v0.17.2 | MIT OR Apache-2.0 | https://github.com/rust-lang/hashbrown |
| heck v0.5.0 | MIT OR Apache-2.0 | https://github.com/withoutboats/heck |
| image v0.25.10 | MIT OR Apache-2.0 | https://github.com/image-rs/image |
| image-webp v0.2.5 | MIT OR Apache-2.0 | https://github.com/image-rs/image-webp |
| indexmap v2.15.0 | Apache-2.0 OR MIT | https://github.com/indexmap-rs/indexmap |
| itoa v1.0.19 | MIT OR Apache-2.0 | https://github.com/dtolnay/itoa |
| libc v0.2.191 | MIT OR Apache-2.0 | https://github.com/rust-lang/libc |
| libdeflater v1.27.1 | Apache-2.0 | https://github.com/libdeflater/libdeflater |
| libdeflate-sys v1.27.1 | Apache-2.0 | https://github.com/libdeflater/libdeflater |
| libwebp-sys v0.9.6 | MIT | https://github.com/NoXF/libwebp-sys |
| log v0.4.35 | MIT OR Apache-2.0 | https://github.com/rust-lang/log |
| memchr v2.8.4 | Unlicense OR MIT | https://github.com/BurntSushi/memchr |
| miniz_oxide v0.8.9 | MIT OR Zlib OR Apache-2.0 | https://github.com/Frommi/miniz_oxide/tree/master/miniz_oxide |
| miniz_oxide v0.9.1 | MIT OR Zlib OR Apache-2.0 | https://github.com/Frommi/miniz_oxide/tree/master/miniz_oxide |
| moxcms v0.8.2 | BSD-3-Clause OR Apache-2.0 | https://github.com/awxkee/moxcms.git |
| mozjpeg-sys v2.2.3 | IJG AND Zlib AND BSD-3-Clause | https://github.com/kornelski/mozjpeg-sys.git |
| num-traits v0.2.19 | MIT OR Apache-2.0 | https://github.com/rust-num/num-traits |
| oxipng v10.2.1 | MIT | https://github.com/oxipng/oxipng |
| png v0.18.1 | MIT OR Apache-2.0 | https://github.com/image-rs/image-png |
| proc-macro2 v1.0.107 | MIT OR Apache-2.0 | https://github.com/dtolnay/proc-macro2 |
| pxfm v0.2.2 | BSD-3-Clause OR Apache-2.0 | https://github.com/awxkee/pxfm |
| quick-error v2.0.1 | MIT/Apache-2.0 | http://github.com/tailhook/quick-error |
| quote v1.0.47 | MIT OR Apache-2.0 | https://github.com/dtolnay/quote |
| rgb v0.8.53 | MIT | https://github.com/kornelski/rust-rgb |
| rustc-hash v2.1.5 | Apache-2.0 OR MIT | https://github.com/rust-lang/rustc-hash |
| serde v1.0.230 | MIT OR Apache-2.0 | https://github.com/serde-rs/serde |
| serde_core v1.0.230 | MIT OR Apache-2.0 | https://github.com/serde-rs/serde |
| serde_derive v1.0.230 | MIT OR Apache-2.0 | https://github.com/serde-rs/serde |
| serde_json v1.0.157 | MIT OR Apache-2.0 | https://github.com/serde-rs/json |
| simd-adler32 v0.3.10 | MIT | https://github.com/mcountryman/simd-adler32 |
| syn v2.0.119 | MIT OR Apache-2.0 | https://github.com/dtolnay/syn |
| syn v3.0.10 | MIT OR Apache-2.0 | https://github.com/dtolnay/syn |
| unicode-ident v1.0.27 | (MIT OR Apache-2.0) AND Unicode-3.0 | https://github.com/dtolnay/unicode-ident |
| webp v0.3.1 | MIT OR Apache-2.0 | https://github.com/jaredforth/webp.git |
| windows v0.101.0 | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows-collections v0.101.0 | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows-core v0.101.0 | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows-future v0.101.0 | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows-implement v0.101.0 | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows-interface v0.101.0 | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows-link v0.101.0 | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows-numerics v0.101.0 | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows-reference v0.101.0 | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows-result v0.101.0 | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows-strings v0.101.0 | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows-sys v0.101.0 | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows-threading v0.101.0 | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows-time v0.101.0 | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| zmij v1.0.23 | MIT | https://github.com/dtolnay/zmij |
| zune-core v0.5.5 | MIT OR Apache-2.0 OR Zlib | https://github.com/etemesi254/zune-image |
| zune-jpeg v0.5.17 | MIT OR Apache-2.0 OR Zlib | https://github.com/etemesi254/zune-image/tree/dev/crates/zune-jpeg |
