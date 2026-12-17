// [q2 patch] This file is not part of upstream image-webp (README.q2.md).

//! MSA (MIPS SIMD, 128-bit) VP8 decode kernels for Q2's X2000.
//!
//! Accelerates `vp8::add_residue`, bilinear `yuv::fill_row_fancy_with_*` (`BPP == 3`),
//! and `vp8::Vp8Decoder::loop_filter` (macroblock, subblock, simple; vertical and
//! horizontal). Output matches the scalar code bit-for-bit across all inputs.
//!
//! Active only on Linux MIPS when `getauxval(AT_HWCAP)` advertises
//! `HWCAP_MIPS_MSA` (and `set_msa` has not turned it off, and
//! `--cfg q2_webp_no_msa` is not set).

use core::sync::atomic::{AtomicU8, Ordering};

/// 0: not looked up; 1: scalar; 2: MSA.
static MSA: AtomicU8 = AtomicU8::new(0);

/// Whether VP8 decode kernels use MSA: on MIPS when the kernel publishes
/// `HWCAP_MIPS_MSA` (and `set_msa` has not turned it off), never elsewhere.
#[inline]
pub(crate) fn msa() -> bool {
    match MSA.load(Ordering::Relaxed) {
        0 => {
            let present = detect();
            MSA.store(if present { 2 } else { 1 }, Ordering::Relaxed);
            present
        }
        state => state == 2,
    }
}

/// `Some(false)`: scalar code; `Some(true)`: MSA where supported;
/// `None`: look up capability again on next use.
pub(crate) fn set_msa(want: Option<bool>) {
    let state = match want {
        None => 0,
        Some(want) => {
            if want && detect() {
                2
            } else {
                1
            }
        }
    };
    MSA.store(state, Ordering::Relaxed);
}

#[cfg(all(target_arch = "mips", target_os = "linux", not(q2_webp_no_msa)))]
fn detect() -> bool {
    extern "C" {
        fn getauxval(kind: core::ffi::c_ulong) -> core::ffi::c_ulong;
    }
    const AT_HWCAP: core::ffi::c_ulong = 16;
    const HWCAP_MIPS_MSA: core::ffi::c_ulong = 1 << 1;
    // SAFETY: getauxval takes no pointers and reads the process auxiliary
    // vector; an unknown key returns 0.
    unsafe { getauxval(AT_HWCAP) & HWCAP_MIPS_MSA != 0 }
}

#[cfg(not(all(target_arch = "mips", target_os = "linux", not(q2_webp_no_msa))))]
fn detect() -> bool {
    false
}

#[cfg(target_arch = "mips")]
mod kernel {
    use core::arch::mips::*;
    use core::mem::transmute as cast;

    #[repr(C, align(16))]
    struct Bytes([i8; 16]);

    #[repr(C, align(16))]
    struct Shuffles([[i8; 16]; 4]);

    // Extract bytes 1..9 into lanes 0..7.
    static SHIFT1: Bytes = Bytes([1, 2, 3, 4, 5, 6, 7, 8, 16, 16, 16, 16, 16, 16, 16, 16]);

    // Interleave R (lo, 0..15), G (hi, 16..31) and B (3rd vector via vshf) into packed RGB.
    static RGB_SHUFFLES: Shuffles = Shuffles([
        [21, 6, 22, 7, 23, 8, 24, 9, 25, 10, 26, 0, 0, 0, 0, 0],
        [0, 1, 16, 2, 3, 17, 4, 5, 18, 6, 7, 19, 8, 9, 20, 10],
        [0, 21, 1, 2, 22, 3, 4, 23, 5, 6, 24, 7, 8, 25, 9, 10],
        [26, 6, 7, 27, 8, 9, 28, 10, 11, 29, 12, 13, 30, 14, 15, 31],
    ]);

    /// Adds a 4x4 `rblock` residual into `pblock` at `(y0, x0)` and clamps to `0..=255`.
    #[target_feature(enable = "msa")]
    pub(super) fn add_residue(
        pblock: &mut [u8],
        rblock: &[i32; 16],
        y0: usize,
        x0: usize,
        stride: usize,
    ) -> bool {
        let Some(last) = y0
            .checked_add(3)
            .and_then(|y| y.checked_mul(stride))
            .and_then(|off| off.checked_add(x0))
            .and_then(|off| off.checked_add(4))
        else {
            return false;
        };
        if last > pblock.len() {
            return false;
        }
        let pp = pblock.as_mut_ptr();
        let rp = rblock.as_ptr();
        // SAFETY: `y0..y0+4` x `x0..x0+4` stays within `pblock` by the checked
        // calculation above, and `rblock` has 16 `i32`s (`4 * 4`).
        unsafe {
            let zero_b = __msa_ldi_b::<0>();
            let zero_w = __msa_ldi_w::<0>();
            let z_h: v8i16 = cast(zero_b);
            let mut row = 0usize;
            while row < 4 {
                let off = (y0 + row) * stride + x0;
                let px4 = (pp.add(off) as *const u32).read_unaligned() as i32;
                let pv: v16i8 = cast(__msa_fill_w(px4));
                let p16: v8i16 = cast(__msa_ilvr_b(zero_b, pv));
                let p32: v4i32 = cast(__msa_ilvr_h(z_h, p16));
                let r32 = __msa_ld_w::<0>(rp.add(row * 4) as *mut u8);
                let sum = __msa_addv_w(p32, r32);
                let clamped = __msa_sat_u_w::<7>(cast(__msa_max_s_w(sum, zero_w)));
                let pck16 = __msa_pckev_h(cast(clamped), cast(clamped));
                let pck8 = __msa_pckev_b(cast(pck16), cast(pck16));
                (pp.add(off) as *mut u32).write_unaligned(__msa_copy_u_w::<0>(cast(pck8)));
                row += 1;
            }
        }
        true
    }

    #[target_feature(enable = "msa")]
    #[inline]
    unsafe fn load_chroma_upsample(
        ptr1: *const u8,
        ptr2: *const u8,
        shift1: v16i8,
        zero_b: v16i8,
        v8: v8i16,
    ) -> (v8i16, v8i16) {
        // SAFETY: Caller guarantees `ptr1` and `ptr2` are readable for 16 bytes.
        unsafe {
            let r1 = __msa_ld_b::<0>(ptr1 as *mut u8);
            let r2 = __msa_ld_b::<0>(ptr2 as *mut u8);
            let r1_s = __msa_vshf_b(shift1, zero_b, r1);
            let r2_s = __msa_vshf_b(shift1, zero_b, r2);
            let a: v8i16 = cast(__msa_ilvr_b(zero_b, r1));
            let b: v8i16 = cast(__msa_ilvr_b(zero_b, r1_s));
            let c: v8i16 = cast(__msa_ilvr_b(zero_b, r2));
            let d: v8i16 = cast(__msa_ilvr_b(zero_b, r2_s));
            let t0 = __msa_addv_h(__msa_addv_h(a, __msa_addv_h(a, a)), c);
            let t1 = __msa_addv_h(__msa_addv_h(b, __msa_addv_h(b, b)), d);
            let t0_3 = __msa_addv_h(t0, __msa_addv_h(t0, t0));
            let t1_3 = __msa_addv_h(t1, __msa_addv_h(t1, t1));
            let even = __msa_srai_h::<4>(__msa_addv_h(__msa_addv_h(t0_3, t1), v8));
            let odd = __msa_srai_h::<4>(__msa_addv_h(__msa_addv_h(t1_3, t0), v8));
            (__msa_ilvr_h(odd, even), __msa_ilvl_h(odd, even))
        }
    }

    struct YuvConsts {
        cy: v4i32,
        cvr: v4i32,
        cvg: v4i32,
        cug: v4i32,
        cub: v4i32,
        or: v4i32,
        og: v4i32,
        ob: v4i32,
    }

    #[target_feature(enable = "msa")]
    #[inline]
    fn clip6(v: v4i32, zero_w: v4i32) -> v4i32 {
        // SAFETY: register-only; MSA comes from target_feature.
        unsafe {
            let s = __msa_srai_w::<6>(v);
            cast(__msa_sat_u_w::<7>(cast(__msa_max_s_w(s, zero_w))))
        }
    }

    #[target_feature(enable = "msa")]
    #[inline]
    fn yuv8_to_rgb8(
        y_h: v8i16,
        u_h: v8i16,
        v_h: v8i16,
        z_h: v8i16,
        zero_w: v4i32,
        k: &YuvConsts,
    ) -> (v8i16, v8i16, v8i16) {
        // SAFETY: register-only; MSA comes from target_feature.
        unsafe {
            let y0: v4i32 = cast(__msa_ilvr_h(z_h, y_h));
            let u0: v4i32 = cast(__msa_ilvr_h(z_h, u_h));
            let v0: v4i32 = cast(__msa_ilvr_h(z_h, v_h));
            let yt0 = __msa_srai_w::<8>(__msa_mulv_w(y0, k.cy));
            let r0 = clip6(__msa_addv_w(__msa_addv_w(yt0, __msa_srai_w::<8>(__msa_mulv_w(v0, k.cvr))), k.or), zero_w);
            let g0 = clip6(__msa_addv_w(__msa_subv_w(__msa_subv_w(yt0, __msa_srai_w::<8>(__msa_mulv_w(u0, k.cug))), __msa_srai_w::<8>(__msa_mulv_w(v0, k.cvg))), k.og), zero_w);
            let b0 = clip6(__msa_addv_w(__msa_addv_w(yt0, __msa_srai_w::<8>(__msa_mulv_w(u0, k.cub))), k.ob), zero_w);

            let y1: v4i32 = cast(__msa_ilvl_h(z_h, y_h));
            let u1: v4i32 = cast(__msa_ilvl_h(z_h, u_h));
            let v1: v4i32 = cast(__msa_ilvl_h(z_h, v_h));
            let yt1 = __msa_srai_w::<8>(__msa_mulv_w(y1, k.cy));
            let r1 = clip6(__msa_addv_w(__msa_addv_w(yt1, __msa_srai_w::<8>(__msa_mulv_w(v1, k.cvr))), k.or), zero_w);
            let g1 = clip6(__msa_addv_w(__msa_subv_w(__msa_subv_w(yt1, __msa_srai_w::<8>(__msa_mulv_w(u1, k.cug))), __msa_srai_w::<8>(__msa_mulv_w(v1, k.cvg))), k.og), zero_w);
            let b1 = clip6(__msa_addv_w(__msa_addv_w(yt1, __msa_srai_w::<8>(__msa_mulv_w(u1, k.cub))), k.ob), zero_w);

            (
                __msa_pckev_h(cast(r1), cast(r0)),
                __msa_pckev_h(cast(g1), cast(g0)),
                __msa_pckev_h(cast(b1), cast(b0)),
            )
        }
    }

    /// Bilinear chroma upsample + YUV->RGB over leading chunks of 8 chroma pairs (16 RGB pixels).
    /// Returns the number of chroma pairs processed.
    #[target_feature(enable = "msa")]
    pub(super) fn fill_row_fancy_pairs_rgb(
        dst: &mut [u8],
        y_row: &[u8],
        u_row_1: &[u8],
        u_row_2: &[u8],
        v_row_1: &[u8],
        v_row_2: &[u8],
    ) -> usize {
        let u_min = u_row_1
            .len()
            .min(u_row_2.len())
            .min(v_row_1.len())
            .min(v_row_2.len());
        if u_min < 16 {
            return 0;
        }
        let max_k = u_min - 16;
        let batches = (max_k / 8 + 1).min(y_row.len() / 16).min(dst.len() / 48);
        if batches == 0 {
            return 0;
        }
        let (dp, yp) = (dst.as_mut_ptr(), y_row.as_ptr());
        let (u1p, u2p) = (u_row_1.as_ptr(), u_row_2.as_ptr());
        let (v1p, v2p) = (v_row_1.as_ptr(), v_row_2.as_ptr());
        // SAFETY: For each `batch < batches`, `k = batch * 8 <= max_k = u_min - 16`
        // keeps `u*[k..k+16]` and `v*[k..k+16]` inside `u_min`; `px + 16 <= y_row.len()`
        // and `3 * px + 48 <= dst.len()`.
        unsafe {
            let zero_b = __msa_ldi_b::<0>();
            let zero_w = __msa_ldi_w::<0>();
            let z_h: v8i16 = cast(zero_b);
            let v8 = __msa_ldi_h::<8>();
            let shift1 = __msa_ld_b::<0>(SHIFT1.0.as_ptr() as *mut u8);
            let table = RGB_SHUFFLES.0.as_ptr() as *mut u8;
            let shf0 = __msa_ld_b::<0>(table);
            let shf1 = __msa_ld_b::<16>(table);
            let shf2 = __msa_ld_b::<32>(table);
            let shf3 = __msa_ld_b::<48>(table);
            let k = YuvConsts {
                cy: __msa_fill_w(19077),
                cvr: __msa_fill_w(26149),
                cvg: __msa_fill_w(13320),
                cug: __msa_fill_w(6419),
                cub: __msa_fill_w(33050),
                or: __msa_fill_w(-14234),
                og: __msa_fill_w(8708),
                ob: __msa_fill_w(-17685),
            };
            let mut batch = 0usize;
            while batch < batches {
                let c_off = batch * 8;
                let p_off = batch * 16;
                let y_raw = __msa_ld_b::<0>(yp.add(p_off) as *mut u8);
                let y_lo: v8i16 = cast(__msa_ilvr_b(zero_b, y_raw));
                let y_hi: v8i16 = cast(__msa_ilvl_b(zero_b, y_raw));
                let (u_lo, u_hi) = load_chroma_upsample(u1p.add(c_off), u2p.add(c_off), shift1, zero_b, v8);
                let (v_lo, v_hi) = load_chroma_upsample(v1p.add(c_off), v2p.add(c_off), shift1, zero_b, v8);
                let (r_lo, g_lo, b_lo) = yuv8_to_rgb8(y_lo, u_lo, v_lo, z_h, zero_w, &k);
                let (r_hi, g_hi, b_hi) = yuv8_to_rgb8(y_hi, u_hi, v_hi, z_h, zero_w, &k);
                let r = __msa_pckev_b(cast(r_hi), cast(r_lo));
                let g = __msa_pckev_b(cast(g_hi), cast(g_lo));
                let b = __msa_pckev_b(cast(b_hi), cast(b_lo));
                let (rg_lo, rg_hi) = (__msa_ilvr_b(g, r), __msa_ilvl_b(g, r));
                let rg_mid = __msa_vshf_b(shf0, g, r);
                let out_p = dp.add(p_off * 3);
                __msa_st_b::<0>(__msa_vshf_b(shf1, b, rg_lo), out_p);
                __msa_st_b::<16>(__msa_vshf_b(shf2, b, rg_mid), out_p);
                __msa_st_b::<32>(__msa_vshf_b(shf3, b, rg_hi), out_p);
                batch += 1;
            }
        }
        batches * 8
    }

    #[target_feature(enable = "msa")]
    #[inline]
    fn u8_to_i16(v: v16u8, zero_b: v16i8, v128: v8i16) -> (v8i16, v8i16) {
        // SAFETY: register-only; MSA comes from target_feature.
        unsafe {
            let lo: v8i16 = cast(__msa_ilvr_b(zero_b, cast(v)));
            let hi: v8i16 = cast(__msa_ilvl_b(zero_b, cast(v)));
            (__msa_subv_h(lo, v128), __msa_subv_h(hi, v128))
        }
    }

    #[target_feature(enable = "msa")]
    #[inline]
    fn i16_to_u8(lo: v8i16, hi: v8i16, v128: v8i16) -> v16u8 {
        // SAFETY: register-only; MSA comes from target_feature.
        unsafe {
            cast(__msa_pckev_b(
                cast(__msa_addv_h(hi, v128)),
                cast(__msa_addv_h(lo, v128)),
            ))
        }
    }

    #[target_feature(enable = "msa")]
    #[inline]
    fn simple_threshold_mask<const WIDE: bool>(
        p1: v16u8,
        p0: v16u8,
        q0: v16u8,
        q1: v16u8,
        edge_u16: v8u16,
        zero_b: v16i8,
    ) -> v16u8 {
        // SAFETY: register-only; MSA comes from target_feature.
        unsafe {
            let d0 = __msa_asub_u_b(p0, q0);
            let d1 = __msa_asub_u_b(p1, q1);
            let lo0: v8i16 = cast(__msa_ilvr_b(zero_b, cast(d0)));
            let lo1: v8i16 = cast(__msa_ilvr_b(zero_b, cast(d1)));
            let sum_lo: v8u16 = cast(__msa_addv_h(__msa_slli_h::<1>(lo0), __msa_srli_h::<1>(lo1)));
            let ok_lo = __msa_cle_u_h(sum_lo, edge_u16);
            let ok_hi = if WIDE {
                let hi0: v8i16 = cast(__msa_ilvl_b(zero_b, cast(d0)));
                let hi1: v8i16 = cast(__msa_ilvl_b(zero_b, cast(d1)));
                let sum_hi: v8u16 = cast(__msa_addv_h(__msa_slli_h::<1>(hi0), __msa_srli_h::<1>(hi1)));
                __msa_cle_u_h(sum_hi, edge_u16)
            } else {
                cast(zero_b)
            };
            cast(__msa_pckev_b(cast(ok_hi), cast(ok_lo)))
        }
    }

    #[target_feature(enable = "msa")]
    #[inline]
    fn interior_mask(
        p3: v16u8,
        p2: v16u8,
        p1: v16u8,
        p0: v16u8,
        q0: v16u8,
        q1: v16u8,
        q2: v16u8,
        q3: v16u8,
        interior_u8: v16u8,
    ) -> v16u8 {
        // SAFETY: register-only; MSA comes from target_feature.
        unsafe {
            let m0 = __msa_max_u_b(__msa_asub_u_b(p3, p2), __msa_asub_u_b(p2, p1));
            let m1 = __msa_max_u_b(__msa_asub_u_b(p1, p0), __msa_asub_u_b(q3, q2));
            let m2 = __msa_max_u_b(__msa_asub_u_b(q2, q1), __msa_asub_u_b(q1, q0));
            let m = __msa_max_u_b(__msa_max_u_b(m0, m1), m2);
            cast(__msa_cle_u_b(m, interior_u8))
        }
    }

    #[target_feature(enable = "msa")]
    #[inline]
    fn hev_mask(
        p1: v16u8,
        p0: v16u8,
        q0: v16u8,
        q1: v16u8,
        hev_u8: v16u8,
    ) -> v16u8 {
        // SAFETY: register-only; MSA comes from target_feature.
        unsafe {
            let m = __msa_max_u_b(__msa_asub_u_b(p1, p0), __msa_asub_u_b(q1, q0));
            cast(__msa_clt_u_b(hev_u8, m))
        }
    }

    #[target_feature(enable = "msa")]
    #[inline]
    fn simple_adjust_half(
        p1: v8i16,
        p0: v8i16,
        q0: v8i16,
        q1: v8i16,
        outer_mask: v8i16,
        v3: v8i16,
        v4: v8i16,
    ) -> (v8i16, v8i16, v8i16) {
        // SAFETY: register-only; MSA comes from target_feature.
        unsafe {
            let outer_raw = __msa_sat_s_h::<7>(__msa_subv_h(p1, q1));
            let outer: v8i16 = cast(__msa_and_v(cast(outer_raw), cast(outer_mask)));
            let d0 = __msa_subv_h(q0, p0);
            let d0_3 = __msa_addv_h(d0, __msa_addv_h(d0, d0));
            let w = __msa_sat_s_h::<7>(__msa_addv_h(outer, d0_3));
            let b = __msa_srai_h::<3>(__msa_sat_s_h::<7>(__msa_addv_h(w, v3)));
            let a = __msa_srai_h::<3>(__msa_sat_s_h::<7>(__msa_addv_h(w, v4)));
            let q0n = __msa_sat_s_h::<7>(__msa_subv_h(q0, a));
            let p0n = __msa_sat_s_h::<7>(__msa_addv_h(p0, b));
            (p0n, q0n, a)
        }
    }

    #[target_feature(enable = "msa")]
    #[inline]
    fn normal_macroblock_half(
        p2: v8i16,
        p1: v8i16,
        p0: v8i16,
        q0: v8i16,
        q1: v8i16,
        q2: v8i16,
        v27: v8i16,
        v18: v8i16,
        v9: v8i16,
        v63: v8i16,
    ) -> (v8i16, v8i16, v8i16, v8i16, v8i16, v8i16, v8i16) {
        // SAFETY: register-only; MSA comes from target_feature.
        unsafe {
            let outer = __msa_sat_s_h::<7>(__msa_subv_h(p1, q1));
            let d0 = __msa_subv_h(q0, p0);
            let w = __msa_sat_s_h::<7>(__msa_addv_h(outer, __msa_addv_h(d0, __msa_addv_h(d0, d0))));
            let a0 = __msa_sat_s_h::<7>(__msa_srai_h::<7>(__msa_addv_h(__msa_mulv_h(v27, w), v63)));
            let a1 = __msa_sat_s_h::<7>(__msa_srai_h::<7>(__msa_addv_h(__msa_mulv_h(v18, w), v63)));
            let a2 = __msa_sat_s_h::<7>(__msa_srai_h::<7>(__msa_addv_h(__msa_mulv_h(v9, w), v63)));
            (
                w,
                __msa_sat_s_h::<7>(__msa_addv_h(p2, a2)),
                __msa_sat_s_h::<7>(__msa_addv_h(p1, a1)),
                __msa_sat_s_h::<7>(__msa_addv_h(p0, a0)),
                __msa_sat_s_h::<7>(__msa_subv_h(q0, a0)),
                __msa_sat_s_h::<7>(__msa_subv_h(q1, a1)),
                __msa_sat_s_h::<7>(__msa_subv_h(q2, a2)),
            )
        }
    }

    #[target_feature(enable = "msa")]
    #[inline]
    fn filter_simple_vecs<const WIDE: bool>(
        p1: v16u8,
        p0: v16u8,
        q0: v16u8,
        q1: v16u8,
        edge_limit: u8,
    ) -> (v16u8, v16u8) {
        // SAFETY: register-only; MSA comes from target_feature.
        unsafe {
            let zero_b = __msa_ldi_b::<0>();
            let v128 = __msa_fill_h(128);
            let v3 = __msa_ldi_h::<3>();
            let v4 = __msa_ldi_h::<4>();
            let all_ones: v8i16 = cast(__msa_ldi_b::<-1>());
            let edge_u16: v8u16 = cast(__msa_fill_h(i32::from(edge_limit)));
            let mask = simple_threshold_mask::<WIDE>(p1, p0, q0, q1, edge_u16, zero_b);

            let (p1_lo, p1_hi) = u8_to_i16(p1, zero_b, v128);
            let (p0_lo, p0_hi) = u8_to_i16(p0, zero_b, v128);
            let (q0_lo, q0_hi) = u8_to_i16(q0, zero_b, v128);
            let (q1_lo, q1_hi) = u8_to_i16(q1, zero_b, v128);
            let (p0n_lo, q0n_lo, _) = simple_adjust_half(p1_lo, p0_lo, q0_lo, q1_lo, all_ones, v3, v4);
            let (p0n_hi, q0n_hi) = if WIDE {
                let (p, q, _) = simple_adjust_half(p1_hi, p0_hi, q0_hi, q1_hi, all_ones, v3, v4);
                (p, q)
            } else {
                (p0_hi, q0_hi)
            };
            let p0n = i16_to_u8(p0n_lo, p0n_hi, v128);
            let q0n = i16_to_u8(q0n_lo, q0n_hi, v128);
            (
                __msa_bsel_v(mask, p0, p0n),
                __msa_bsel_v(mask, q0, q0n),
            )
        }
    }

    #[target_feature(enable = "msa")]
    #[inline]
    fn filter_subblock_vecs<const WIDE: bool>(
        p3: v16u8,
        p2: v16u8,
        p1: v16u8,
        p0: v16u8,
        q0: v16u8,
        q1: v16u8,
        q2: v16u8,
        q3: v16u8,
        hev_threshold: u8,
        interior_limit: u8,
        edge_limit: u8,
    ) -> (v16u8, v16u8, v16u8, v16u8) {
        // SAFETY: register-only; MSA comes from target_feature.
        unsafe {
            let zero_b = __msa_ldi_b::<0>();
            let v128 = __msa_fill_h(128);
            let v1 = __msa_ldi_h::<1>();
            let v3 = __msa_ldi_h::<3>();
            let v4 = __msa_ldi_h::<4>();
            let edge_u16: v8u16 = cast(__msa_fill_h(i32::from(edge_limit)));
            let int_u8: v16u8 = cast(__msa_fill_b(interior_limit as i32));
            let hev_u8: v16u8 = cast(__msa_fill_b(hev_threshold as i32));

            let fmask = __msa_and_v(
                simple_threshold_mask::<WIDE>(p1, p0, q0, q1, edge_u16, zero_b),
                interior_mask(p3, p2, p1, p0, q0, q1, q2, q3, int_u8),
            );
            let hmask = hev_mask(p1, p0, q0, q1, hev_u8);
            let outer_mask_lo: v8i16 = cast(__msa_ilvr_b(cast(hmask), cast(hmask)));
            let non_hv_mask = __msa_and_v(fmask, __msa_nor_v(hmask, hmask));

            let (p1_lo, p1_hi) = u8_to_i16(p1, zero_b, v128);
            let (p0_lo, p0_hi) = u8_to_i16(p0, zero_b, v128);
            let (q0_lo, q0_hi) = u8_to_i16(q0, zero_b, v128);
            let (q1_lo, q1_hi) = u8_to_i16(q1, zero_b, v128);

            let (p0n_lo, q0n_lo, a_lo) =
                simple_adjust_half(p1_lo, p0_lo, q0_lo, q1_lo, outer_mask_lo, v3, v4);
            let as_lo = __msa_srai_h::<1>(__msa_addv_h(a_lo, v1));
            let q1n_lo = __msa_sat_s_h::<7>(__msa_subv_h(q1_lo, as_lo));
            let p1n_lo = __msa_sat_s_h::<7>(__msa_addv_h(p1_lo, as_lo));

            let (p1n_hi, p0n_hi, q0n_hi, q1n_hi) = if WIDE {
                let outer_mask_hi: v8i16 = cast(__msa_ilvl_b(cast(hmask), cast(hmask)));
                let (p0n_hi, q0n_hi, a_hi) =
                    simple_adjust_half(p1_hi, p0_hi, q0_hi, q1_hi, outer_mask_hi, v3, v4);
                let as_hi = __msa_srai_h::<1>(__msa_addv_h(a_hi, v1));
                (
                    __msa_sat_s_h::<7>(__msa_addv_h(p1_hi, as_hi)),
                    p0n_hi,
                    q0n_hi,
                    __msa_sat_s_h::<7>(__msa_subv_h(q1_hi, as_hi)),
                )
            } else {
                (p1_hi, p0_hi, q0_hi, q1_hi)
            };

            let p1c = i16_to_u8(p1n_lo, p1n_hi, v128);
            let p0c = i16_to_u8(p0n_lo, p0n_hi, v128);
            let q0c = i16_to_u8(q0n_lo, q0n_hi, v128);
            let q1c = i16_to_u8(q1n_lo, q1n_hi, v128);

            (
                __msa_bsel_v(non_hv_mask, p1, p1c),
                __msa_bsel_v(fmask, p0, p0c),
                __msa_bsel_v(fmask, q0, q0c),
                __msa_bsel_v(non_hv_mask, q1, q1c),
            )
        }
    }

    #[target_feature(enable = "msa")]
    #[inline]
    fn filter_macroblock_vecs<const WIDE: bool>(
        p3: v16u8,
        p2: v16u8,
        p1: v16u8,
        p0: v16u8,
        q0: v16u8,
        q1: v16u8,
        q2: v16u8,
        q3: v16u8,
        hev_threshold: u8,
        interior_limit: u8,
        edge_limit: u8,
    ) -> (v16u8, v16u8, v16u8, v16u8, v16u8, v16u8) {
        // SAFETY: register-only; MSA comes from target_feature.
        unsafe {
            let zero_b = __msa_ldi_b::<0>();
            let v128 = __msa_fill_h(128);
            let v3 = __msa_ldi_h::<3>();
            let v4 = __msa_ldi_h::<4>();
            let v9 = __msa_ldi_h::<9>();
            let v18 = __msa_fill_h(18);
            let v27 = __msa_fill_h(27);
            let v63 = __msa_fill_h(63);
            let edge_u16: v8u16 = cast(__msa_fill_h(i32::from(edge_limit)));
            let int_u8: v16u8 = cast(__msa_fill_b(interior_limit as i32));
            let hev_u8: v16u8 = cast(__msa_fill_b(hev_threshold as i32));

            let fmask = __msa_and_v(
                simple_threshold_mask::<WIDE>(p1, p0, q0, q1, edge_u16, zero_b),
                interior_mask(p3, p2, p1, p0, q0, q1, q2, q3, int_u8),
            );
            let hmask = hev_mask(p1, p0, q0, q1, hev_u8);
            let non_hv_mask = __msa_and_v(fmask, __msa_nor_v(hmask, hmask));

            let (p2_lo, p2_hi) = u8_to_i16(p2, zero_b, v128);
            let (p1_lo, p1_hi) = u8_to_i16(p1, zero_b, v128);
            let (p0_lo, p0_hi) = u8_to_i16(p0, zero_b, v128);
            let (q0_lo, q0_hi) = u8_to_i16(q0, zero_b, v128);
            let (q1_lo, q1_hi) = u8_to_i16(q1, zero_b, v128);
            let (q2_lo, q2_hi) = u8_to_i16(q2, zero_b, v128);

            let (w_lo, p2n_lo, p1n_lo, p0n_lo, q0n_lo, q1n_lo, q2n_lo) =
                normal_macroblock_half(p2_lo, p1_lo, p0_lo, q0_lo, q1_lo, q2_lo, v27, v18, v9, v63);
            let b_hv_lo = __msa_srai_h::<3>(__msa_sat_s_h::<7>(__msa_addv_h(w_lo, v3)));
            let a_hv_lo = __msa_srai_h::<3>(__msa_sat_s_h::<7>(__msa_addv_h(w_lo, v4)));
            let p0h_lo = __msa_sat_s_h::<7>(__msa_addv_h(p0_lo, b_hv_lo));
            let q0h_lo = __msa_sat_s_h::<7>(__msa_subv_h(q0_lo, a_hv_lo));

            let (p2n_hi, p1n_hi, p0n_hi, q0n_hi, q1n_hi, q2n_hi, p0h_hi, q0h_hi) = if WIDE {
                let (w_hi, p2n, p1n, p0n, q0n, q1n, q2n) =
                    normal_macroblock_half(p2_hi, p1_hi, p0_hi, q0_hi, q1_hi, q2_hi, v27, v18, v9, v63);
                let b_hv = __msa_srai_h::<3>(__msa_sat_s_h::<7>(__msa_addv_h(w_hi, v3)));
                let a_hv = __msa_srai_h::<3>(__msa_sat_s_h::<7>(__msa_addv_h(w_hi, v4)));
                (
                    p2n,
                    p1n,
                    p0n,
                    q0n,
                    q1n,
                    q2n,
                    __msa_sat_s_h::<7>(__msa_addv_h(p0_hi, b_hv)),
                    __msa_sat_s_h::<7>(__msa_subv_h(q0_hi, a_hv)),
                )
            } else {
                (p2_hi, p1_hi, p0_hi, q0_hi, q1_hi, q2_hi, p0_hi, q0_hi)
            };

            let p2c = i16_to_u8(p2n_lo, p2n_hi, v128);
            let p1c = i16_to_u8(p1n_lo, p1n_hi, v128);
            let p0_norm = i16_to_u8(p0n_lo, p0n_hi, v128);
            let q0_norm = i16_to_u8(q0n_lo, q0n_hi, v128);
            let p0_hv = i16_to_u8(p0h_lo, p0h_hi, v128);
            let q0_hv = i16_to_u8(q0h_lo, q0h_hi, v128);
            let q1c = i16_to_u8(q1n_lo, q1n_hi, v128);
            let q2c = i16_to_u8(q2n_lo, q2n_hi, v128);

            let p0c = __msa_bsel_v(hmask, p0_norm, p0_hv);
            let q0c = __msa_bsel_v(hmask, q0_norm, q0_hv);
            (
                __msa_bsel_v(non_hv_mask, p2, p2c),
                __msa_bsel_v(non_hv_mask, p1, p1c),
                __msa_bsel_v(fmask, p0, p0c),
                __msa_bsel_v(fmask, q0, q0c),
                __msa_bsel_v(non_hv_mask, q1, q1c),
                __msa_bsel_v(non_hv_mask, q2, q2c),
            )
        }
    }

    #[target_feature(enable = "msa")]
    #[inline]
    unsafe fn load8(p: *const u8) -> v16u8 {
        // SAFETY: Caller guarantees `p` is readable for 8 bytes.
        unsafe {
            let lo = (p as *const u32).read_unaligned() as i32;
            let hi = (p.add(4) as *const u32).read_unaligned() as i32;
            cast(__msa_insert_w::<1>(__msa_fill_w(lo), hi))
        }
    }

    #[target_feature(enable = "msa")]
    #[inline]
    unsafe fn store8(p: *mut u8, v: v16u8) {
        // SAFETY: Caller guarantees `p` is writable for 8 bytes.
        unsafe {
            (p as *mut u32).write_unaligned(__msa_copy_u_w::<0>(cast(v)));
            (p.add(4) as *mut u32).write_unaligned(__msa_copy_u_w::<1>(cast(v)));
        }
    }

    #[target_feature(enable = "msa")]
    #[inline]
    unsafe fn load16(p: *const u8) -> v16u8 {
        // SAFETY: Caller guarantees `p` is readable for 16 bytes.
        unsafe { cast(__msa_ld_b::<0>(p as *mut u8)) }
    }

    #[target_feature(enable = "msa")]
    #[inline]
    unsafe fn store16(p: *mut u8, v: v16u8) {
        // SAFETY: Caller guarantees `p` is writable for 16 bytes.
        unsafe { __msa_st_b::<0>(cast(v), p) }
    }

    #[target_feature(enable = "msa")]
    #[inline]
    fn transpose_8x8(r: [v16u8; 8]) -> [v16u8; 8] {
        // SAFETY: register-only; MSA comes from target_feature.
        unsafe {
            let t0 = __msa_ilvr_b(cast(r[1]), cast(r[0]));
            let t1 = __msa_ilvr_b(cast(r[3]), cast(r[2]));
            let t2 = __msa_ilvr_b(cast(r[5]), cast(r[4]));
            let t3 = __msa_ilvr_b(cast(r[7]), cast(r[6]));
            let u0 = __msa_ilvr_h(cast(t1), cast(t0));
            let u1 = __msa_ilvl_h(cast(t1), cast(t0));
            let u2 = __msa_ilvr_h(cast(t3), cast(t2));
            let u3 = __msa_ilvl_h(cast(t3), cast(t2));
            let c01: v16i8 = cast(__msa_ilvr_w(cast(u2), cast(u0)));
            let c23: v16i8 = cast(__msa_ilvl_w(cast(u2), cast(u0)));
            let c45: v16i8 = cast(__msa_ilvr_w(cast(u3), cast(u1)));
            let c67: v16i8 = cast(__msa_ilvl_w(cast(u3), cast(u1)));
            [
                cast(c01),
                cast(__msa_ilvl_d(cast(c01), cast(c01))),
                cast(c23),
                cast(__msa_ilvl_d(cast(c23), cast(c23))),
                cast(c45),
                cast(__msa_ilvl_d(cast(c45), cast(c45))),
                cast(c67),
                cast(__msa_ilvl_d(cast(c67), cast(c67))),
            ]
        }
    }

    #[target_feature(enable = "msa")]
    #[inline]
    fn combine_cols_16(lo: [v16u8; 8], hi: [v16u8; 8]) -> [v16u8; 8] {
        // SAFETY: register-only; MSA comes from target_feature.
        unsafe {
            [
                cast(__msa_ilvr_d(cast(hi[0]), cast(lo[0]))),
                cast(__msa_ilvr_d(cast(hi[1]), cast(lo[1]))),
                cast(__msa_ilvr_d(cast(hi[2]), cast(lo[2]))),
                cast(__msa_ilvr_d(cast(hi[3]), cast(lo[3]))),
                cast(__msa_ilvr_d(cast(hi[4]), cast(lo[4]))),
                cast(__msa_ilvr_d(cast(hi[5]), cast(lo[5]))),
                cast(__msa_ilvr_d(cast(hi[6]), cast(lo[6]))),
                cast(__msa_ilvr_d(cast(hi[7]), cast(lo[7]))),
            ]
        }
    }

    #[target_feature(enable = "msa")]
    #[inline]
    fn hi_halves(cols: [v16u8; 8]) -> [v16u8; 8] {
        // SAFETY: register-only; MSA comes from target_feature.
        unsafe {
            [
                cast(__msa_ilvl_d(cast(cols[0]), cast(cols[0]))),
                cast(__msa_ilvl_d(cast(cols[1]), cast(cols[1]))),
                cast(__msa_ilvl_d(cast(cols[2]), cast(cols[2]))),
                cast(__msa_ilvl_d(cast(cols[3]), cast(cols[3]))),
                cast(__msa_ilvl_d(cast(cols[4]), cast(cols[4]))),
                cast(__msa_ilvl_d(cast(cols[5]), cast(cols[5]))),
                cast(__msa_ilvl_d(cast(cols[6]), cast(cols[6]))),
                cast(__msa_ilvl_d(cast(cols[7]), cast(cols[7]))),
            ]
        }
    }

    fn vert_bounds(pixels_len: usize, point: usize, stride: usize, w: usize) -> bool {
        let Some(four_s) = stride.checked_mul(4) else { return false };
        if point < four_s { return false; }
        stride
            .checked_mul(3)
            .and_then(|o| point.checked_add(o))
            .and_then(|o| o.checked_add(w))
            .is_some_and(|e| e <= pixels_len)
    }

    fn horiz_bounds(pixels_len: usize, start: usize, stride: usize, rows: usize) -> bool {
        rows.checked_sub(1)
            .and_then(|r| r.checked_mul(stride))
            .and_then(|o| start.checked_add(o))
            .and_then(|o| o.checked_add(8))
            .is_some_and(|e| e <= pixels_len)
    }

    #[target_feature(enable = "msa")]
    pub(super) fn simple_vertical_16(
        edge_limit: u8,
        pixels: &mut [u8],
        point: usize,
        stride: usize,
    ) -> bool {
        if !vert_bounds(pixels.len(), point, stride, 16) { return false; }
        let p = pixels.as_mut_ptr();
        // SAFETY: `point - 4*stride .. point + 3*stride + 16` stays inside `pixels`.
        unsafe {
            let p1 = load16(p.add(point - 2 * stride));
            let p0 = load16(p.add(point - stride));
            let q0 = load16(p.add(point));
            let q1 = load16(p.add(point + stride));
            let (p0n, q0n) = filter_simple_vecs::<true>(p1, p0, q0, q1, edge_limit);
            store16(p.add(point - stride), p0n);
            store16(p.add(point), q0n);
        }
        true
    }

    #[target_feature(enable = "msa")]
    pub(super) fn subblock_vertical_batch(
        w: usize,
        hev_threshold: u8,
        interior_limit: u8,
        edge_limit: u8,
        pixels: &mut [u8],
        point: usize,
        stride: usize,
    ) -> bool {
        if !(w == 8 || w == 16) || !vert_bounds(pixels.len(), point, stride, w) {
            return false;
        }
        let p = pixels.as_mut_ptr();
        // SAFETY: `point - 4*stride .. point + 3*stride + w` stays inside `pixels`.
        unsafe {
            if w == 16 {
                let p3 = load16(p.add(point - 4 * stride));
                let p2 = load16(p.add(point - 3 * stride));
                let p1 = load16(p.add(point - 2 * stride));
                let p0 = load16(p.add(point - stride));
                let q0 = load16(p.add(point));
                let q1 = load16(p.add(point + stride));
                let q2 = load16(p.add(point + 2 * stride));
                let q3 = load16(p.add(point + 3 * stride));
                let (p1n, p0n, q0n, q1n) = filter_subblock_vecs::<true>(
                    p3, p2, p1, p0, q0, q1, q2, q3,
                    hev_threshold, interior_limit, edge_limit,
                );
                store16(p.add(point - 2 * stride), p1n);
                store16(p.add(point - stride), p0n);
                store16(p.add(point), q0n);
                store16(p.add(point + stride), q1n);
            } else {
                let p3 = load8(p.add(point - 4 * stride));
                let p2 = load8(p.add(point - 3 * stride));
                let p1 = load8(p.add(point - 2 * stride));
                let p0 = load8(p.add(point - stride));
                let q0 = load8(p.add(point));
                let q1 = load8(p.add(point + stride));
                let q2 = load8(p.add(point + 2 * stride));
                let q3 = load8(p.add(point + 3 * stride));
                let (p1n, p0n, q0n, q1n) = filter_subblock_vecs::<false>(
                    p3, p2, p1, p0, q0, q1, q2, q3,
                    hev_threshold, interior_limit, edge_limit,
                );
                store8(p.add(point - 2 * stride), p1n);
                store8(p.add(point - stride), p0n);
                store8(p.add(point), q0n);
                store8(p.add(point + stride), q1n);
            }
        }
        true
    }

    #[target_feature(enable = "msa")]
    pub(super) fn macroblock_vertical_batch(
        w: usize,
        hev_threshold: u8,
        interior_limit: u8,
        edge_limit: u8,
        pixels: &mut [u8],
        point: usize,
        stride: usize,
    ) -> bool {
        if !(w == 8 || w == 16) || !vert_bounds(pixels.len(), point, stride, w) {
            return false;
        }
        let p = pixels.as_mut_ptr();
        // SAFETY: `point - 4*stride .. point + 3*stride + w` stays inside `pixels`.
        unsafe {
            if w == 16 {
                let p3 = load16(p.add(point - 4 * stride));
                let p2 = load16(p.add(point - 3 * stride));
                let p1 = load16(p.add(point - 2 * stride));
                let p0 = load16(p.add(point - stride));
                let q0 = load16(p.add(point));
                let q1 = load16(p.add(point + stride));
                let q2 = load16(p.add(point + 2 * stride));
                let q3 = load16(p.add(point + 3 * stride));
                let (p2n, p1n, p0n, q0n, q1n, q2n) = filter_macroblock_vecs::<true>(
                    p3, p2, p1, p0, q0, q1, q2, q3,
                    hev_threshold, interior_limit, edge_limit,
                );
                store16(p.add(point - 3 * stride), p2n);
                store16(p.add(point - 2 * stride), p1n);
                store16(p.add(point - stride), p0n);
                store16(p.add(point), q0n);
                store16(p.add(point + stride), q1n);
                store16(p.add(point + 2 * stride), q2n);
            } else {
                let p3 = load8(p.add(point - 4 * stride));
                let p2 = load8(p.add(point - 3 * stride));
                let p1 = load8(p.add(point - 2 * stride));
                let p0 = load8(p.add(point - stride));
                let q0 = load8(p.add(point));
                let q1 = load8(p.add(point + stride));
                let q2 = load8(p.add(point + 2 * stride));
                let q3 = load8(p.add(point + 3 * stride));
                let (p2n, p1n, p0n, q0n, q1n, q2n) = filter_macroblock_vecs::<false>(
                    p3, p2, p1, p0, q0, q1, q2, q3,
                    hev_threshold, interior_limit, edge_limit,
                );
                store8(p.add(point - 3 * stride), p2n);
                store8(p.add(point - 2 * stride), p1n);
                store8(p.add(point - stride), p0n);
                store8(p.add(point), q0n);
                store8(p.add(point + stride), q1n);
                store8(p.add(point + 2 * stride), q2n);
            }
        }
        true
    }

    #[target_feature(enable = "msa")]
    #[inline]
    unsafe fn load_rows_8(p: *const u8, stride: usize) -> [v16u8; 8] {
        // SAFETY: Caller guarantees 8 rows `stride` apart, 8 bytes each are readable.
        unsafe {
            [
                load8(p),
                load8(p.add(stride)),
                load8(p.add(2 * stride)),
                load8(p.add(3 * stride)),
                load8(p.add(4 * stride)),
                load8(p.add(5 * stride)),
                load8(p.add(6 * stride)),
                load8(p.add(7 * stride)),
            ]
        }
    }

    #[target_feature(enable = "msa")]
    #[inline]
    unsafe fn store_rows_8(p: *mut u8, stride: usize, r: [v16u8; 8]) {
        // SAFETY: Caller guarantees 8 rows `stride` apart, 8 bytes each are writable.
        unsafe {
            store8(p, r[0]);
            store8(p.add(stride), r[1]);
            store8(p.add(2 * stride), r[2]);
            store8(p.add(3 * stride), r[3]);
            store8(p.add(4 * stride), r[4]);
            store8(p.add(5 * stride), r[5]);
            store8(p.add(6 * stride), r[6]);
            store8(p.add(7 * stride), r[7]);
        }
    }

    #[target_feature(enable = "msa")]
    pub(super) fn simple_horizontal_16(
        edge_limit: u8,
        pixels: &mut [u8],
        start: usize,
        stride: usize,
    ) -> bool {
        if !horiz_bounds(pixels.len(), start, stride, 16) { return false; }
        let p = pixels.as_mut_ptr();
        // SAFETY: 16 rows `stride` apart starting at `start`, 8 bytes each stay inside `pixels`.
        unsafe {
            let bp = p.add(start);
            let r_lo = load_rows_8(bp, stride);
            let r_hi = load_rows_8(bp.add(8 * stride), stride);
            let cols = combine_cols_16(transpose_8x8(r_lo), transpose_8x8(r_hi));
            let (p0n, q0n) = filter_simple_vecs::<true>(cols[2], cols[3], cols[4], cols[5], edge_limit);
            let out_cols = [cols[0], cols[1], cols[2], p0n, q0n, cols[5], cols[6], cols[7]];
            store_rows_8(bp, stride, transpose_8x8(out_cols));
            store_rows_8(bp.add(8 * stride), stride, transpose_8x8(hi_halves(out_cols)));
        }
        true
    }

    #[target_feature(enable = "msa")]
    pub(super) fn subblock_horizontal_batch(
        rows: usize,
        hev_threshold: u8,
        interior_limit: u8,
        edge_limit: u8,
        pixels: &mut [u8],
        start: usize,
        stride: usize,
    ) -> bool {
        if !(rows == 8 || rows == 16) || !horiz_bounds(pixels.len(), start, stride, rows) {
            return false;
        }
        let p = pixels.as_mut_ptr();
        // SAFETY: `rows` rows `stride` apart starting at `start`, 8 bytes each stay inside `pixels`.
        unsafe {
            let bp = p.add(start);
            if rows == 16 {
                let r_lo = load_rows_8(bp, stride);
                let r_hi = load_rows_8(bp.add(8 * stride), stride);
                let cols = combine_cols_16(transpose_8x8(r_lo), transpose_8x8(r_hi));
                let (p1n, p0n, q0n, q1n) = filter_subblock_vecs::<true>(
                    cols[0], cols[1], cols[2], cols[3], cols[4], cols[5], cols[6], cols[7],
                    hev_threshold, interior_limit, edge_limit,
                );
                let out_cols = [cols[0], cols[1], p1n, p0n, q0n, q1n, cols[6], cols[7]];
                store_rows_8(bp, stride, transpose_8x8(out_cols));
                store_rows_8(bp.add(8 * stride), stride, transpose_8x8(hi_halves(out_cols)));
            } else {
                let r = load_rows_8(bp, stride);
                let cols = transpose_8x8(r);
                let (p1n, p0n, q0n, q1n) = filter_subblock_vecs::<false>(
                    cols[0], cols[1], cols[2], cols[3], cols[4], cols[5], cols[6], cols[7],
                    hev_threshold, interior_limit, edge_limit,
                );
                let out_cols = [cols[0], cols[1], p1n, p0n, q0n, q1n, cols[6], cols[7]];
                store_rows_8(bp, stride, transpose_8x8(out_cols));
            }
        }
        true
    }

    #[target_feature(enable = "msa")]
    pub(super) fn macroblock_horizontal_batch(
        rows: usize,
        hev_threshold: u8,
        interior_limit: u8,
        edge_limit: u8,
        pixels: &mut [u8],
        start: usize,
        stride: usize,
    ) -> bool {
        if !(rows == 8 || rows == 16) || !horiz_bounds(pixels.len(), start, stride, rows) {
            return false;
        }
        let p = pixels.as_mut_ptr();
        // SAFETY: `rows` rows `stride` apart starting at `start`, 8 bytes each stay inside `pixels`.
        unsafe {
            let bp = p.add(start);
            if rows == 16 {
                let r_lo = load_rows_8(bp, stride);
                let r_hi = load_rows_8(bp.add(8 * stride), stride);
                let cols = combine_cols_16(transpose_8x8(r_lo), transpose_8x8(r_hi));
                let (p2n, p1n, p0n, q0n, q1n, q2n) = filter_macroblock_vecs::<true>(
                    cols[0], cols[1], cols[2], cols[3], cols[4], cols[5], cols[6], cols[7],
                    hev_threshold, interior_limit, edge_limit,
                );
                let out_cols = [cols[0], p2n, p1n, p0n, q0n, q1n, q2n, cols[7]];
                store_rows_8(bp, stride, transpose_8x8(out_cols));
                store_rows_8(bp.add(8 * stride), stride, transpose_8x8(hi_halves(out_cols)));
            } else {
                let r = load_rows_8(bp, stride);
                let cols = transpose_8x8(r);
                let (p2n, p1n, p0n, q0n, q1n, q2n) = filter_macroblock_vecs::<false>(
                    cols[0], cols[1], cols[2], cols[3], cols[4], cols[5], cols[6], cols[7],
                    hev_threshold, interior_limit, edge_limit,
                );
                let out_cols = [cols[0], p2n, p1n, p0n, q0n, q1n, q2n, cols[7]];
                store_rows_8(bp, stride, transpose_8x8(out_cols));
            }
        }
        true
    }
}

#[inline]
pub(crate) fn add_residue(
    pblock: &mut [u8],
    rblock: &[i32; 16],
    y0: usize,
    x0: usize,
    stride: usize,
) -> bool {
    #[cfg(target_arch = "mips")]
    if msa() {
        // SAFETY: the kernel published HWCAP_MIPS_MSA for this process.
        return unsafe { kernel::add_residue(pblock, rblock, y0, x0, stride) };
    }
    let _ = (pblock, rblock, y0, x0, stride);
    false
}

#[inline]
pub(crate) fn fill_row_fancy_pairs_rgb(
    dst: &mut [u8],
    y_row: &[u8],
    u_row_1: &[u8],
    u_row_2: &[u8],
    v_row_1: &[u8],
    v_row_2: &[u8],
) -> usize {
    #[cfg(target_arch = "mips")]
    if msa() {
        // SAFETY: the kernel published HWCAP_MIPS_MSA for this process.
        return unsafe {
            kernel::fill_row_fancy_pairs_rgb(dst, y_row, u_row_1, u_row_2, v_row_1, v_row_2)
        };
    }
    let _ = (dst, y_row, u_row_1, u_row_2, v_row_1, v_row_2);
    0
}

#[inline]
pub(crate) fn simple_segment_vertical_16(
    edge_limit: u8,
    pixels: &mut [u8],
    point: usize,
    stride: usize,
) -> bool {
    #[cfg(target_arch = "mips")]
    if msa() {
        // SAFETY: the kernel published HWCAP_MIPS_MSA for this process.
        return unsafe { kernel::simple_vertical_16(edge_limit, pixels, point, stride) };
    }
    let _ = (edge_limit, pixels, point, stride);
    false
}

#[inline]
pub(crate) fn subblock_filter_vertical_batch(
    w: usize,
    hev_threshold: u8,
    interior_limit: u8,
    edge_limit: u8,
    pixels: &mut [u8],
    point: usize,
    stride: usize,
) -> bool {
    #[cfg(target_arch = "mips")]
    if msa() {
        // SAFETY: the kernel published HWCAP_MIPS_MSA for this process.
        return unsafe {
            kernel::subblock_vertical_batch(
                w,
                hev_threshold,
                interior_limit,
                edge_limit,
                pixels,
                point,
                stride,
            )
        };
    }
    let _ = (w, hev_threshold, interior_limit, edge_limit, pixels, point, stride);
    false
}

#[inline]
pub(crate) fn macroblock_filter_vertical_batch(
    w: usize,
    hev_threshold: u8,
    interior_limit: u8,
    edge_limit: u8,
    pixels: &mut [u8],
    point: usize,
    stride: usize,
) -> bool {
    #[cfg(target_arch = "mips")]
    if msa() {
        // SAFETY: the kernel published HWCAP_MIPS_MSA for this process.
        return unsafe {
            kernel::macroblock_vertical_batch(
                w,
                hev_threshold,
                interior_limit,
                edge_limit,
                pixels,
                point,
                stride,
            )
        };
    }
    let _ = (w, hev_threshold, interior_limit, edge_limit, pixels, point, stride);
    false
}

#[inline]
pub(crate) fn simple_segment_horizontal_16(
    edge_limit: u8,
    pixels: &mut [u8],
    start: usize,
    stride: usize,
) -> bool {
    #[cfg(target_arch = "mips")]
    if msa() {
        // SAFETY: the kernel published HWCAP_MIPS_MSA for this process.
        return unsafe { kernel::simple_horizontal_16(edge_limit, pixels, start, stride) };
    }
    let _ = (edge_limit, pixels, start, stride);
    false
}

#[inline]
pub(crate) fn subblock_filter_horizontal_batch(
    rows: usize,
    hev_threshold: u8,
    interior_limit: u8,
    edge_limit: u8,
    pixels: &mut [u8],
    start: usize,
    stride: usize,
) -> bool {
    #[cfg(target_arch = "mips")]
    if msa() {
        // SAFETY: the kernel published HWCAP_MIPS_MSA for this process.
        return unsafe {
            kernel::subblock_horizontal_batch(
                rows,
                hev_threshold,
                interior_limit,
                edge_limit,
                pixels,
                start,
                stride,
            )
        };
    }
    let _ = (rows, hev_threshold, interior_limit, edge_limit, pixels, start, stride);
    false
}

#[inline]
pub(crate) fn macroblock_filter_horizontal_batch(
    rows: usize,
    hev_threshold: u8,
    interior_limit: u8,
    edge_limit: u8,
    pixels: &mut [u8],
    start: usize,
    stride: usize,
) -> bool {
    #[cfg(target_arch = "mips")]
    if msa() {
        // SAFETY: the kernel published HWCAP_MIPS_MSA for this process.
        return unsafe {
            kernel::macroblock_horizontal_batch(
                rows,
                hev_threshold,
                interior_limit,
                edge_limit,
                pixels,
                start,
                stride,
            )
        };
    }
    let _ = (rows, hev_threshold, interior_limit, edge_limit, pixels, start, stride);
    false
}

/// Compares all MSA WebP kernels bit-for-bit against scalar implementations
/// across generated inputs (`image_webp::q2::check`).
pub(crate) fn check(seed: u64, rounds: usize) -> Result<usize, String> {
    use crate::loop_filter;
    use crate::yuv;

    let prev = msa();
    let mut state = seed | 1;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let mut checked = 0usize;

    let make_bytes = |n: usize, r: usize, next: &mut dyn FnMut() -> u64| -> Vec<u8> {
        let edges = [0u8, 1, 2, 127, 128, 129, 253, 254, 255];
        (0..n)
            .map(|_| {
                if r % 4 == 0 {
                    edges[(next() as usize) % edges.len()]
                } else {
                    (next() >> 24) as u8
                }
            })
            .collect()
    };

    for r in 0..rounds {
        // 1. add_residue
        let stride = 24;
        let base_p = make_bytes(10 * stride, r, &mut next);
        let mut res = [0i32; 16];
        for slot in &mut res {
            *slot = ((next() as i32) >> 22) - 50;
        }
        let mut s_out = base_p.clone();
        set_msa(Some(false));
        crate::vp8::add_residue_ref(&mut s_out, &res, 2, 3, stride);
        set_msa(Some(true));
        let mut m_out = base_p;
        crate::vp8::add_residue_ref(&mut m_out, &res, 2, 3, stride);
        if s_out != m_out {
            set_msa(if prev { None } else { Some(false) });
            return Err(format!("add_residue mismatch at round {r}"));
        }
        checked += 1;

        // 2. fill_rgb_buffer_fancy::<3> across varied widths & heights (covers both 1_uv and 2_uv)
        for &(w, h) in &[(33usize, 4usize), (64, 5), (97, 6)] {
            let bw = (w + 15) & !15;
            let bh = (h + 15) & !15;
            let cw = bw / 2;
            let y_buf = make_bytes(bw * bh, r, &mut next);
            let u_buf = make_bytes(cw * (bh / 2), r + 1, &mut next);
            let v_buf = make_bytes(cw * (bh / 2), r + 2, &mut next);
            let mut s_rgb = vec![0u8; w * h * 3];
            let mut m_rgb = vec![0u8; w * h * 3];
            set_msa(Some(false));
            yuv::fill_rgb_buffer_fancy::<3>(&mut s_rgb, &y_buf, &u_buf, &v_buf, w, h, bw);
            set_msa(Some(true));
            yuv::fill_rgb_buffer_fancy::<3>(&mut m_rgb, &y_buf, &u_buf, &v_buf, w, h, bw);
            if s_rgb != m_rgb {
                set_msa(if prev { None } else { Some(false) });
                return Err(format!("yuv_fancy {w}x{h} mismatch at round {r}"));
            }
            checked += 1;
        }

        // 3. Loop filters (simple/subblock/macroblock x vertical/horizontal x w=8/16)
        let hev = (next() as u8) & 3;
        let interior = (next() as u8) & 63;
        let edge = if r % 16 == 0 { 255 } else { (next() as u8) & 127 };

        for w in [8usize, 16usize] {
            let lstride = w + (r % 3) * 8;
            let base = make_bytes(16 * lstride, r + w, &mut next);
            let point = 4 * lstride;
            let start = 0usize;

            // vertical subblock
            let mut sv = base.clone();
            let mut mv = base.clone();
            set_msa(Some(false));
            for x in 0..w {
                loop_filter::subblock_filter_vertical(hev, interior, edge, &mut sv, point + x, lstride);
            }
            set_msa(Some(true));
            if !subblock_filter_vertical_batch(w, hev, interior, edge, &mut mv, point, lstride) {
                for x in 0..w {
                    loop_filter::subblock_filter_vertical(hev, interior, edge, &mut mv, point + x, lstride);
                }
            }
            if sv != mv {
                set_msa(if prev { None } else { Some(false) });
                return Err(format!("subblock_vertical w={w} round={r}"));
            }

            // vertical macroblock
            let mut sv = base.clone();
            let mut mv = base.clone();
            set_msa(Some(false));
            for x in 0..w {
                loop_filter::macroblock_filter_vertical(hev, interior, edge, &mut sv, point + x, lstride);
            }
            set_msa(Some(true));
            if !macroblock_filter_vertical_batch(w, hev, interior, edge, &mut mv, point, lstride) {
                for x in 0..w {
                    loop_filter::macroblock_filter_vertical(hev, interior, edge, &mut mv, point + x, lstride);
                }
            }
            if sv != mv {
                set_msa(if prev { None } else { Some(false) });
                return Err(format!("macroblock_vertical w={w} round={r}"));
            }

            // horizontal subblock
            let hstride = 8 + (r % 3) * 8;
            let hbase = make_bytes(w * hstride, r + w + 1, &mut next);
            let mut sh = hbase.clone();
            let mut mh = hbase.clone();
            set_msa(Some(false));
            for y in 0..w {
                loop_filter::subblock_filter_horizontal(hev, interior, edge, &mut sh[start + y * hstride..][..8]);
            }
            set_msa(Some(true));
            if !subblock_filter_horizontal_batch(w, hev, interior, edge, &mut mh, start, hstride) {
                for y in 0..w {
                    loop_filter::subblock_filter_horizontal(hev, interior, edge, &mut mh[start + y * hstride..][..8]);
                }
            }
            if sh != mh {
                set_msa(if prev { None } else { Some(false) });
                return Err(format!("subblock_horizontal rows={w} round={r}"));
            }

            // horizontal macroblock
            let mut sh = hbase.clone();
            let mut mh = hbase.clone();
            set_msa(Some(false));
            for y in 0..w {
                loop_filter::macroblock_filter_horizontal(hev, interior, edge, &mut sh[start + y * hstride..][..8]);
            }
            set_msa(Some(true));
            if !macroblock_filter_horizontal_batch(w, hev, interior, edge, &mut mh, start, hstride) {
                for y in 0..w {
                    loop_filter::macroblock_filter_horizontal(hev, interior, edge, &mut mh[start + y * hstride..][..8]);
                }
            }
            if sh != mh {
                set_msa(if prev { None } else { Some(false) });
                return Err(format!("macroblock_horizontal rows={w} round={r}"));
            }

            if w == 16 {
                // simple vertical 16
                let mut sv = base.clone();
                let mut mv = base;
                set_msa(Some(false));
                for x in 0..16 {
                    loop_filter::simple_segment_vertical(edge, &mut sv, point + x, lstride);
                }
                set_msa(Some(true));
                if !simple_segment_vertical_16(edge, &mut mv, point, lstride) {
                    for x in 0..16 {
                        loop_filter::simple_segment_vertical(edge, &mut mv, point + x, lstride);
                    }
                }
                if sv != mv {
                    set_msa(if prev { None } else { Some(false) });
                    return Err(format!("simple_vertical_16 round={r}"));
                }

                // simple horizontal 16
                let mut sh = hbase.clone();
                let mut mh = hbase;
                set_msa(Some(false));
                for y in 0..16 {
                    loop_filter::simple_segment_horizontal(edge, &mut sh[start + y * hstride..][..8]);
                }
                set_msa(Some(true));
                if !simple_segment_horizontal_16(edge, &mut mh, start, hstride) {
                    for y in 0..16 {
                        loop_filter::simple_segment_horizontal(edge, &mut mh[start + y * hstride..][..8]);
                    }
                }
                if sh != mh {
                    set_msa(if prev { None } else { Some(false) });
                    return Err(format!("simple_horizontal_16 round={r}"));
                }
            }
            checked += 4;
        }
    }

    set_msa(if prev { None } else { Some(false) });
    Ok(checked)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn q2msa_check_matches_scalar() {
        #[cfg(all(target_arch = "mips", not(q2_webp_no_msa)))]
        assert!(msa(), "expected HWCAP_MIPS_MSA on MIPS test target");
        let compared = check(0x7765_6270_7132, 64).unwrap();
        assert!(compared >= 64 * 12);
    }
}
