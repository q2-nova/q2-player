# symphonia-core 0.5.5, patched: bounded allocations, non-zero time base, and MSA FFT/IMDCT

The damaged-file controls exercise demuxing and decoding with generated corrupt inputs and bound individual allocations. The release profile aborts if the allocator cannot honor a request. On Q2's X2000, `dsp/q2msa.rs` also accelerates `Fft::transform` and `Imdct::imdct` using 128-bit MIPS MSA.

| Item | Value |
| --- | --- |
| Base | symphonia-core 0.5.5 from crates.io: `.cargo_vcs_info.json` (upstream commit `6d533f26150953a882a6a111ebd13f0abf7129d5`, path `symphonia-core`), crate SHA256 `ea00cc4f79b7f6bb7ff87eddc065a1066f3a43fe1875979056672c9ef948c2af` |
| Removed from the crate's files | `Cargo.lock`, `.cargo-ok` |
| Added | this file, `q2-robust.patch` (the earlier allocation patch), `src/dsp/q2msa.rs` |
| Licence | MPL-2.0 (`Cargo.toml`). The changed and added files stay under MPL-2.0 |
| Wired by | `[patch.crates-io] symphonia-core = { path = "crates/vendor/symphonia-core" }` in the workspace `Cargo.toml` |

Changed lines are marked `[q2 patch]`.

## What changed

| Place | Upstream | Here |
| --- | --- | --- |
| `io::ReadBytes::read_boxed_slice_exact`, `read_boxed_slice` | `vec![0u8; len]`, then the read | capacity `min(len, Q2_READ_STEP)` (64 KiB), then growth in 64 KiB steps as the bytes arrive. An audio packet is one allocation of its length, as before; a length the stream cannot supply ends in the read error without the allocation |
| `io::Q2_READ_STEP`, `io::Q2_MAX_TAG_BYTES` | none | the step above, and the 64 KiB limit past which the patched symphonia-metadata and symphonia-format-isomp4 skip a tag value or attached picture unread |
| `units::TimeBase::new` | panics on a zero numerator or denominator | a zero becomes 1. The MP4 demuxer refuses a zero timescale before it gets here; the other callers pass sample rates, and the player refuses a stream whose decoded rate is 0 |
| `dsp::fft::Fft::transform`, `dsp::mdct::no_simd::Imdct::imdct` | scalar Rust complex/twiddle loops | MIPS MSA (`dsp/q2msa.rs`) gated on `getauxval(AT_HWCAP) & HWCAP_MIPS_MSA` (and disabled cleanly with `--cfg q2_dsp_no_msa`), matching scalar output bit-for-bit (`to_bits()`) |

## Switches & Checks

- `symphonia_core::q2::msa()`, `set_msa(Some(false | true) | None)`
- `symphonia_core::q2::check_dsp()`: compares MSA and scalar FFT (`32..=1024`) and IMDCT (`32..=2048`) bit-for-bit
- Host tests: `cargo test --offline --locked -p symphonia-core --lib`

Every demuxer and metadata reader calls `read_boxed_slice_exact`, the
unvendored ones (Ogg, RIFF, `symphonia-utils-xiph`) included, so the first
row bounds all of them by the bytes the file holds.

## Not changed

A length field that the file can satisfy still allocates its bytes: a
damaged field in a 500 MB audiobook can read up to the rest of the file. The
readers that take lengths from tags, tables and samples apply their own
limits (`symphonia-metadata/README.q2.md`,
`symphonia-format-isomp4/README.q2.md`). The Ogg reader uses the shared bound based on incoming bytes. The patched RIFF reader also applies packet and metadata limits.
