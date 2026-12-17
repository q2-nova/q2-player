# image-webp 0.2.4, patched: MSA VP8 loop filter, YUV->RGB, and residue add

Hand-written MIPS MSA kernels for lossy WebP VP8 decoding on Q2's X2000.

| Item | Value |
| --- | --- |
| Base | image-webp 0.2.4 from crates.io |
| Removed from crate | `.cargo-ok`, `Cargo.lock`, upstream `encoder.rs` dev-dependency test module |
| Added | `README.q2.md`, `src/q2msa.rs` |
| License | MIT OR Apache-2.0 (`LICENSE-MIT`, `LICENSE-APACHE`). Added/changed files stay under the same terms |
| Wired by | `[patch.crates-io] image-webp = { path = "crates/vendor/image-webp" }` in the workspace `Cargo.toml` |

Changed lines are marked `[q2 patch]`.

## What changed

Output is bit-for-bit identical to the scalar `image-webp` implementation across
every input. On non-MIPS targets, or when `--cfg q2_webp_no_msa` is enabled or
`getauxval(AT_HWCAP) & HWCAP_MIPS_MSA == 0`, the upstream scalar paths run
unchanged.

- `vp8::add_residue`: 4x4 MSA integer residue addition and 0..=255 clamp
- `yuv::fill_row_fancy_with_2_uv_rows::<3>` and `fill_row_fancy_with_1_uv_row::<3>`:
  16-pixel MSA bilinear chroma upsampling and BT.601 YUV->RGB packing
- `vp8::Vp8Decoder::loop_filter`: 16-lane luma and 8-lane chroma MSA loop
  filtering (simple, subblock, macroblock; vertical and 8x8/16x8 transposed horizontal)

## Switches & Checks

- `image_webp::q2::msa()`, `image_webp::q2::set_msa(Some(false | true) | None)`
- `image_webp::q2::check(seed, rounds)`: compares MSA against scalar across all accelerated kernels
- `--cfg q2_webp_no_msa`: compiles without hardware MSA capability detection
- Host tests: `cargo test --offline --locked -p image-webp`
