# png 0.18.1, patched: MSA scanline unfiltering

Hand-written MIPS MSA kernels for PNG scanline unfiltering on Q2's X2000.
Measured with hardware counters on the Q2 (`phase1-rc7`), decoding
`image/cover.png` (`1200x1200` RGB): `png::filter::unfilter` is `54.09%` of
CPU cycles (1199 `Paeth` rows and 1 `Sub` row).

| Item | Value |
| --- | --- |
| Base | png 0.18.1 from crates.io (commit `2a3f980245e3ae38b82ade96533e7b450e8477bb`), crate SHA256 `60769b8b31b2a9f263dae2776c37b1b28ae246943cf719eb6946a1db05128a61` |
| Removed from crate | `.cargo-ok`, `Cargo.lock`, `benches/`, `examples/`, and upstream dev-dependency test harnesses in `src/lib.rs`, `src/decoder/stream.rs`, `src/encoder.rs` |
| Added | `README.q2.md`, `src/filter/q2msa.rs` |
| License | MIT OR Apache-2.0 (`LICENSE-MIT`, `LICENSE-APACHE`). Added/changed files stay under the same terms |
| Wired by | `[patch.crates-io] png = { path = "crates/vendor/png" }` in the workspace `Cargo.toml` |

Changed lines are marked `[q2 patch]`.

## What changed

Output is bit-for-bit identical to the scalar `unfilter` implementation for
every filter (`Up`, `Sub`, `Avg`, `Paeth`), pixel stride, and length (including
short or mismatched previous rows). On non-MIPS targets, or when `--cfg q2_png_no_msa`
is enabled or `getauxval(AT_HWCAP) & HWCAP_MIPS_MSA == 0`, the upstream scalar
paths run unchanged.

| Filter | Upstream on MIPS | Here, with MSA |
| --- | --- | --- |
| `Up` | scalar byte loop | 16 bytes/iter `addv.b` + scalar tail |
| `Sub` (`bpp` 3, 4) | scalar per-pixel loop | 4-pixel prefix sum with `vshf.b` + `addv.b` + scalar tail |
| `Avg` (`bpp` 3, 4, non-empty `previous`) | scalar `((above + lprev) / 2)` loop | 4-pixel loop with `ave_u.b` + `addv.b` + scalar tail |
| `Paeth` (`bpp` 3, 4, non-empty `previous`) | scalar 3/4-channel `filter_paeth` | 4-pixel branchless `v8i16` `filter_paeth_stbi` across all 3/4 channels simultaneously |

## Switches & Checks

- `png::q2::msa()`, `png::q2::set_msa(Some(false | true) | None)`
- `png::q2::check(seed, rounds)`: compares MSA against scalar across `Up`/`Sub`/`Avg`/`Paeth` x `bpp` 3/4 x edge & random inputs
- `--cfg q2_png_no_msa`: compiles without hardware MSA capability detection
- Host tests: `cargo test --offline --locked -p png`
