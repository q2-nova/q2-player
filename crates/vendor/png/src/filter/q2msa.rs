// [q2 patch] This file is not part of upstream png (README.q2.md).

//! MSA (MIPS SIMD, 128-bit) scanline unfilter kernels for Q2's X2000.
//!
//! Replaces `Up`, `Sub` (bpp 3/4), `Avg` (bpp 3/4, non-empty previous row) and
//! `Paeth` (bpp 3/4, non-empty previous row) in `filter::unfilter` and
//! `filter::paeth::unfilter`. Every byte produced matches the scalar code
//! bit-for-bit across all lengths and inputs.
//!
//! Active only on Linux MIPS when `getauxval(AT_HWCAP)` advertises
//! `HWCAP_MIPS_MSA` (and `set_msa` has not turned it off, and
//! `--cfg q2_png_no_msa` is not set).

use core::sync::atomic::{AtomicU8, Ordering};

#[cfg(target_arch = "mips")]
use super::paeth::filter_paeth;

/// 0: not looked up; 1: scalar; 2: MSA.
static MSA: AtomicU8 = AtomicU8::new(0);

/// Whether the PNG unfilter kernels use MSA: on MIPS when the kernel publishes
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

/// `Some(false)`: scalar code; `Some(true)`: MSA where the processor has it;
/// `None`: look the capability up again at the next use.
#[allow(dead_code)]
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

#[cfg(all(target_arch = "mips", target_os = "linux", not(q2_png_no_msa)))]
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

#[cfg(not(all(target_arch = "mips", target_os = "linux", not(q2_png_no_msa))))]
fn detect() -> bool {
    false
}

#[cfg(target_arch = "mips")]
mod kernel {
    use core::arch::mips::*;
    use core::mem::transmute as cast;

    #[repr(C, align(16))]
    struct Ctrl([i8; 16]);

    // `vshf.b(ctrl, hi, lo)`: indices 0..15 pick from `lo`, 16..31 from `hi`.
    static CTRL_SHIFT4: Ctrl = Ctrl([16, 16, 16, 16, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]);
    static CTRL_SHIFT8: Ctrl = Ctrl([16, 16, 16, 16, 16, 16, 16, 16, 0, 1, 2, 3, 4, 5, 6, 7]);
    static RGB_TO_RGB0: Ctrl = Ctrl([0, 1, 2, 16, 3, 4, 5, 16, 6, 7, 8, 16, 9, 10, 11, 16]);
    static RGB0_TO_RGB: Ctrl = Ctrl([0, 1, 2, 4, 5, 6, 8, 9, 10, 12, 13, 14, 15, 15, 15, 15]);
    static RGB_SPLIT1: Ctrl = Ctrl([12, 13, 14, 0, 15, 16, 17, 0, 18, 19, 20, 0, 21, 22, 23, 0]);
    static RGB_SPLIT2: Ctrl = Ctrl([8, 9, 10, 0, 11, 12, 13, 0, 14, 15, 16, 0, 17, 18, 19, 0]);
    static RGB_SPLIT3: Ctrl = Ctrl([4, 5, 6, 0, 7, 8, 9, 0, 10, 11, 12, 0, 13, 14, 15, 0]);
    static RGB_PACK0: Ctrl = Ctrl([0, 1, 2, 4, 5, 6, 8, 9, 10, 12, 13, 14, 16, 17, 18, 20]);
    static RGB_PACK1: Ctrl = Ctrl([5, 6, 8, 9, 10, 12, 13, 14, 16, 17, 18, 20, 21, 22, 24, 25]);
    static RGB_PACK2: Ctrl = Ctrl([10, 12, 13, 14, 16, 17, 18, 20, 21, 22, 24, 25, 26, 28, 29, 30]);

    struct Rgb48Ctrls {
        s0: v16i8,
        s1: v16i8,
        s2: v16i8,
        s3: v16i8,
        p0: v16i8,
        p1: v16i8,
        p2: v16i8,
    }

    #[target_feature(enable = "msa")]
    #[inline]
    unsafe fn load_rgb48_ctrls() -> Rgb48Ctrls {
        // SAFETY: All static Ctrl tables are valid 16-byte arrays.
        unsafe {
            Rgb48Ctrls {
                s0: __msa_ld_b::<0>(RGB_TO_RGB0.0.as_ptr() as *mut u8),
                s1: __msa_ld_b::<0>(RGB_SPLIT1.0.as_ptr() as *mut u8),
                s2: __msa_ld_b::<0>(RGB_SPLIT2.0.as_ptr() as *mut u8),
                s3: __msa_ld_b::<0>(RGB_SPLIT3.0.as_ptr() as *mut u8),
                p0: __msa_ld_b::<0>(RGB_PACK0.0.as_ptr() as *mut u8),
                p1: __msa_ld_b::<0>(RGB_PACK1.0.as_ptr() as *mut u8),
                p2: __msa_ld_b::<0>(RGB_PACK2.0.as_ptr() as *mut u8),
            }
        }
    }

    #[target_feature(enable = "msa")]
    #[inline]
    unsafe fn load_expand_rgb48(ptr: *const u8, zero: v16i8, k: &Rgb48Ctrls) -> [v16i8; 4] {
        // SAFETY: Caller guarantees `ptr` is readable for 48 bytes.
        unsafe {
            let r0 = __msa_ld_b::<0>(ptr as *mut u8);
            let r1 = __msa_ld_b::<16>(ptr as *mut u8);
            let r2 = __msa_ld_b::<32>(ptr as *mut u8);
            [
                __msa_vshf_b(k.s0, zero, r0),
                __msa_vshf_b(k.s1, r1, r0),
                __msa_vshf_b(k.s2, r2, r1),
                __msa_vshf_b(k.s3, r2, r2),
            ]
        }
    }

    #[target_feature(enable = "msa")]
    #[inline]
    unsafe fn store_pack_rgb48(ptr: *mut u8, g: [v16i8; 4], k: &Rgb48Ctrls) {
        // SAFETY: Caller guarantees `ptr` is writable for 48 bytes.
        unsafe {
            __msa_st_b::<0>(__msa_vshf_b(k.p0, g[1], g[0]), ptr);
            __msa_st_b::<16>(__msa_vshf_b(k.p1, g[2], g[1]), ptr);
            __msa_st_b::<32>(__msa_vshf_b(k.p2, g[3], g[2]), ptr);
        }
    }

    /// `Up`: `current[i] = current[i].wrapping_add(previous[i])`, 16 bytes/iter.
    #[target_feature(enable = "msa")]
    pub(super) fn up(previous: &[u8], current: &mut [u8]) {
        let n = current.len().min(previous.len());
        let vec_end = n & !15;
        let (p, c) = (previous.as_ptr(), current.as_mut_ptr());
        let mut i = 0;
        // SAFETY: `i + 16 <= vec_end <= n <= min(previous.len(), current.len())`.
        // MSA `ld.b`/`st.b` accept unaligned pointers.
        unsafe {
            while i < vec_end {
                let cv = __msa_ld_b::<0>(c.add(i));
                let pv = __msa_ld_b::<0>(p.add(i) as *mut u8);
                __msa_st_b::<0>(__msa_addv_b(cv, pv), c.add(i));
                i += 16;
            }
        }
        while i < n {
            current[i] = current[i].wrapping_add(previous[i]);
            i += 1;
        }
    }

    /// `Sub` for `bpp == 4` (`current` processed in 4-byte pixel chunks).
    #[target_feature(enable = "msa")]
    pub(super) fn sub_bpp4(current: &mut [u8]) {
        let n = current.len() & !3;
        let c = current.as_mut_ptr();
        let mut i = 0usize;
        let mut prev = [0u8; 4];
        // SAFETY: Every vector iteration checks `i + 16 <= n <= current.len()`,
        // so 16-byte loads/stores stay in bounds.
        unsafe {
            let zero = __msa_ldi_b::<0>();
            let shf4 = __msa_ld_b::<0>(CTRL_SHIFT4.0.as_ptr() as *mut u8);
            let shf8 = __msa_ld_b::<0>(CTRL_SHIFT8.0.as_ptr() as *mut u8);
            let mut prev_v = zero;
            while i + 16 <= n {
                let mut v = __msa_ld_b::<0>(c.add(i));
                v = __msa_addv_b(v, __msa_vshf_b(shf4, zero, v));
                v = __msa_addv_b(v, __msa_vshf_b(shf8, zero, v));
                v = __msa_addv_b(v, prev_v);
                __msa_st_b::<0>(v, c.add(i));
                prev_v = cast(__msa_splati_w::<3>(cast(v)));
                i += 16;
            }
            if i > 0 {
                let w = __msa_copy_u_w::<0>(cast(prev_v));
                prev = w.to_le_bytes();
            }
        }
        while i < n {
            let new_px = [
                current[i].wrapping_add(prev[0]),
                current[i + 1].wrapping_add(prev[1]),
                current[i + 2].wrapping_add(prev[2]),
                current[i + 3].wrapping_add(prev[3]),
            ];
            current[i..i + 4].copy_from_slice(&new_px);
            prev = new_px;
            i += 4;
        }
    }

    /// `Sub` for `bpp == 3`: expands 4 pixels (12 bytes) into 16, runs the
    /// same 4-wide prefix sum, compacts to 12 bytes, and stores `3 * u32`.
    #[target_feature(enable = "msa")]
    pub(super) fn sub_bpp3(current: &mut [u8]) {
        let raw_len = current.len();
        let n = (raw_len / 3) * 3;
        let c = current.as_mut_ptr();
        let mut i = 0usize;
        let mut prev = [0u8; 4];
        // SAFETY: `i + 16 <= raw_len` guarantees the 16-byte load is strictly
        // inside `current`; only 12 bytes (`c + i .. c + i + 12`) are written.
        unsafe {
            let zero = __msa_ldi_b::<0>();
            let shf4 = __msa_ld_b::<0>(CTRL_SHIFT4.0.as_ptr() as *mut u8);
            let shf8 = __msa_ld_b::<0>(CTRL_SHIFT8.0.as_ptr() as *mut u8);
            let expand = __msa_ld_b::<0>(RGB_TO_RGB0.0.as_ptr() as *mut u8);
            let compact = __msa_ld_b::<0>(RGB0_TO_RGB.0.as_ptr() as *mut u8);
            let k = load_rgb48_ctrls();
            let mut prev_v = zero;
            while i + 48 <= raw_len {
                let g = load_expand_rgb48(c.add(i), zero, &k);
                let mut out = [zero; 4];
                for m in 0..4 {
                    let mut v = __msa_addv_b(g[m], __msa_vshf_b(shf4, zero, g[m]));
                    v = __msa_addv_b(v, __msa_vshf_b(shf8, zero, v));
                    v = __msa_addv_b(v, prev_v);
                    prev_v = cast(__msa_splati_w::<3>(cast(v)));
                    out[m] = v;
                }
                store_pack_rgb48(c.add(i), out, &k);
                i += 48;
            }
            while i + 16 <= raw_len {
                let raw = __msa_ld_b::<0>(c.add(i));
                let mut v = __msa_vshf_b(expand, zero, raw);
                v = __msa_addv_b(v, __msa_vshf_b(shf4, zero, v));
                v = __msa_addv_b(v, __msa_vshf_b(shf8, zero, v));
                v = __msa_addv_b(v, prev_v);
                prev_v = cast(__msa_splati_w::<3>(cast(v)));
                let packed = __msa_vshf_b(compact, v, v);
                core::ptr::write_unaligned(c.add(i) as *mut u32, __msa_copy_u_w::<0>(cast(packed)));
                core::ptr::write_unaligned(c.add(i + 4) as *mut u32, __msa_copy_u_w::<1>(cast(packed)));
                core::ptr::write_unaligned(c.add(i + 8) as *mut u32, __msa_copy_u_w::<2>(cast(packed)));
                i += 12;
            }
            if i > 0 {
                let w = __msa_copy_u_w::<0>(cast(prev_v));
                prev = w.to_le_bytes();
            }
        }
        while i < n {
            let new_px = [
                current[i].wrapping_add(prev[0]),
                current[i + 1].wrapping_add(prev[1]),
                current[i + 2].wrapping_add(prev[2]),
            ];
            current[i..i + 3].copy_from_slice(&new_px);
            prev[..3].copy_from_slice(&new_px);
            i += 3;
        }
    }

    /// Four-pixel `Avg` inner step on `v16u8` pixels `[px0, px1, px2, px3]`.
    #[target_feature(enable = "msa")]
    #[inline]
    fn avg4(a_init: v16u8, cur: v16u8, prev: v16u8) -> (v16u8, v16u8) {
        // SAFETY: register-only; MSA comes from target_feature.
        // `__msa_ave_u_b(x, y)` computes `(x + y) >> 1` (rounded down), matching
        // `((above as u16 + lprev as u16) / 2) as u8`.
        unsafe {
            let a0: v16u8 = cast(__msa_addv_b(cast(cur), cast(__msa_ave_u_b(a_init, prev))));
            let c1: v16i8 = cast(__msa_splati_w::<1>(cast(cur)));
            let p1: v16u8 = cast(__msa_splati_w::<1>(cast(prev)));
            let a1: v16u8 = cast(__msa_addv_b(c1, cast(__msa_ave_u_b(a0, p1))));
            let c2: v16i8 = cast(__msa_splati_w::<2>(cast(cur)));
            let p2: v16u8 = cast(__msa_splati_w::<2>(cast(prev)));
            let a2: v16u8 = cast(__msa_addv_b(c2, cast(__msa_ave_u_b(a1, p2))));
            let c3: v16i8 = cast(__msa_splati_w::<3>(cast(cur)));
            let p3: v16u8 = cast(__msa_splati_w::<3>(cast(prev)));
            let a3: v16u8 = cast(__msa_addv_b(c3, cast(__msa_ave_u_b(a2, p3))));
            let w01 = __msa_ilvr_w(cast(a1), cast(a0));
            let w23 = __msa_ilvr_w(cast(a3), cast(a2));
            let out: v16u8 = cast(__msa_ilvr_d(cast(w23), cast(w01)));
            (out, a3)
        }
    }

    /// `Avg` for `bpp == 4` when `previous` is non-empty.
    #[target_feature(enable = "msa")]
    pub(super) fn avg_bpp4(previous: &[u8], current: &mut [u8]) {
        let n = current.len().min(previous.len()) & !3;
        let (p, c) = (previous.as_ptr(), current.as_mut_ptr());
        let mut i = 0usize;
        let mut lprev = [0u8; 4];
        // SAFETY: `i + 16 <= n <= min(previous.len(), current.len())`.
        unsafe {
            let mut a: v16u8 = cast(__msa_ldi_b::<0>());
            while i + 16 <= n {
                let cur: v16u8 = cast(__msa_ld_b::<0>(c.add(i)));
                let prev: v16u8 = cast(__msa_ld_b::<0>(p.add(i) as *mut u8));
                let (out, next_a) = avg4(a, cur, prev);
                __msa_st_b::<0>(cast(out), c.add(i));
                a = next_a;
                i += 16;
            }
            if i > 0 {
                lprev = __msa_copy_u_w::<0>(cast(a)).to_le_bytes();
            }
        }
        while i < n {
            let new_px = [
                current[i].wrapping_add(((previous[i] as u16 + lprev[0] as u16) / 2) as u8),
                current[i + 1].wrapping_add(((previous[i + 1] as u16 + lprev[1] as u16) / 2) as u8),
                current[i + 2].wrapping_add(((previous[i + 2] as u16 + lprev[2] as u16) / 2) as u8),
                current[i + 3].wrapping_add(((previous[i + 3] as u16 + lprev[3] as u16) / 2) as u8),
            ];
            current[i..i + 4].copy_from_slice(&new_px);
            lprev = new_px;
            i += 4;
        }
    }

    /// `Avg` for `bpp == 3` when `previous` is non-empty.
    #[target_feature(enable = "msa")]
    pub(super) fn avg_bpp3(previous: &[u8], current: &mut [u8]) {
        let min_len = current.len().min(previous.len());
        let n = (min_len / 3) * 3;
        let (p, c) = (previous.as_ptr(), current.as_mut_ptr());
        let mut i = 0usize;
        let mut lprev = [0u8; 4];
        // SAFETY: `i + 16 <= min_len <= min(previous.len(), current.len())`.
        unsafe {
            let zero = __msa_ldi_b::<0>();
            let expand = __msa_ld_b::<0>(RGB_TO_RGB0.0.as_ptr() as *mut u8);
            let compact = __msa_ld_b::<0>(RGB0_TO_RGB.0.as_ptr() as *mut u8);
            let k = load_rgb48_ctrls();
            let mut a: v16u8 = cast(zero);
            while i + 48 <= min_len {
                let cg = load_expand_rgb48(c.add(i), zero, &k);
                let pg = load_expand_rgb48(p.add(i), zero, &k);
                let mut out = [zero; 4];
                for m in 0..4 {
                    let (v, next_a) = avg4(a, cast(cg[m]), cast(pg[m]));
                    out[m] = cast(v);
                    a = next_a;
                }
                store_pack_rgb48(c.add(i), out, &k);
                i += 48;
            }
            while i + 16 <= min_len {
                let cur_raw = __msa_ld_b::<0>(c.add(i));
                let prev_raw = __msa_ld_b::<0>(p.add(i) as *mut u8);
                let cur: v16u8 = cast(__msa_vshf_b(expand, zero, cur_raw));
                let prev: v16u8 = cast(__msa_vshf_b(expand, zero, prev_raw));
                let (out, next_a) = avg4(a, cur, prev);
                let packed = __msa_vshf_b(compact, cast(out), cast(out));
                core::ptr::write_unaligned(c.add(i) as *mut u32, __msa_copy_u_w::<0>(cast(packed)));
                core::ptr::write_unaligned(c.add(i + 4) as *mut u32, __msa_copy_u_w::<1>(cast(packed)));
                core::ptr::write_unaligned(c.add(i + 8) as *mut u32, __msa_copy_u_w::<2>(cast(packed)));
                a = next_a;
                i += 12;
            }
            if i > 0 {
                lprev = __msa_copy_u_w::<0>(cast(a)).to_le_bytes();
            }
        }
        while i < n {
            let new_px = [
                current[i].wrapping_add(((previous[i] as u16 + lprev[0] as u16) / 2) as u8),
                current[i + 1].wrapping_add(((previous[i + 1] as u16 + lprev[1] as u16) / 2) as u8),
                current[i + 2].wrapping_add(((previous[i + 2] as u16 + lprev[2] as u16) / 2) as u8),
            ];
            current[i..i + 3].copy_from_slice(&new_px);
            lprev[..3].copy_from_slice(&new_px);
            i += 3;
        }
    }

    /// One pixel's branchless `filter_paeth_stbi` across lanes 0..3 (`v8i16`).
    /// `c3mb` holds `3 * c - b` in the corresponding lanes (0..3 or 4..7).
    #[target_feature(enable = "msa")]
    #[inline]
    fn paeth_step(a: v8i16, b: v8i16, c: v8i16, c3mb: v8i16, raw: v8i16, mask_ff: v16u8) -> v8i16 {
        // SAFETY: register-only; MSA comes from target_feature.
        unsafe {
            let thresh = __msa_subv_h(c3mb, a);
            let lo = __msa_min_s_h(a, b);
            let hi = __msa_max_s_h(a, b);
            let m0: v16u8 = cast(__msa_cle_s_h(hi, thresh));
            let m1: v16u8 = cast(__msa_cle_s_h(thresh, lo));
            let t0 = __msa_bsel_v(m0, cast(c), cast(lo));
            let pred: v8i16 = cast(__msa_bsel_v(m1, t0, cast(hi)));
            cast(__msa_and_v(cast(__msa_addv_h(raw, pred)), mask_ff))
        }
    }

    /// Four-pixel `Paeth` inner step on 16-byte `[px0, px1, px2, px3]`.
    /// Returns `(packed_out, next_a, next_c)` where `next_a` and `next_c`
    /// hold `px3`'s decoded and previous-row channels in lanes 0..3 (`v8i16`).
    #[target_feature(enable = "msa")]
    #[inline]
    fn paeth4(
        mut a: v8i16,
        mut prev_c: v8i16,
        cur_bytes: v16i8,
        prev_bytes: v16i8,
        zero: v16i8,
        mask_ff: v16u8,
    ) -> (v16i8, v8i16, v8i16) {
        // SAFETY: register-only; MSA comes from target_feature.
        unsafe {
            let b01: v8i16 = cast(__msa_ilvr_b(zero, prev_bytes));
            let b23: v8i16 = cast(__msa_ilvl_b(zero, prev_bytes));
            let r01: v8i16 = cast(__msa_ilvr_b(zero, cur_bytes));
            let r23: v8i16 = cast(__msa_ilvl_b(zero, cur_bytes));

            let b1: v8i16 = cast(__msa_ilvl_d(cast(b01), cast(b01)));
            let b3: v8i16 = cast(__msa_ilvl_d(cast(b23), cast(b23)));
            let c01: v8i16 = cast(__msa_ilvr_d(cast(b01), cast(prev_c)));
            let c23: v8i16 = cast(__msa_ilvr_d(cast(b23), cast(b1)));

            let c3mb_01 = __msa_subv_h(__msa_addv_h(c01, __msa_addv_h(c01, c01)), b01);
            let c3mb_23 = __msa_subv_h(__msa_addv_h(c23, __msa_addv_h(c23, c23)), b23);

            let c1: v8i16 = cast(__msa_ilvl_d(cast(c01), cast(c01)));
            let c3: v8i16 = cast(__msa_ilvl_d(cast(c23), cast(c23)));
            let c3mb_1: v8i16 = cast(__msa_ilvl_d(cast(c3mb_01), cast(c3mb_01)));
            let c3mb_3: v8i16 = cast(__msa_ilvl_d(cast(c3mb_23), cast(c3mb_23)));
            let r1: v8i16 = cast(__msa_ilvl_d(cast(r01), cast(r01)));
            let r3: v8i16 = cast(__msa_ilvl_d(cast(r23), cast(r23)));

            let a0 = paeth_step(a, b01, prev_c, c3mb_01, r01, mask_ff);
            let a1 = paeth_step(a0, b1, c1, c3mb_1, r1, mask_ff);
            let a2 = paeth_step(a1, b23, b1, c3mb_23, r23, mask_ff);
            let a3 = paeth_step(a2, b3, c3, c3mb_3, r3, mask_ff);

            a = a3;
            prev_c = b3;
            let out01 = __msa_ilvr_d(cast(a1), cast(a0));
            let out23 = __msa_ilvr_d(cast(a3), cast(a2));
            (__msa_pckev_b(cast(out23), cast(out01)), a, prev_c)
        }
    }

    /// `Paeth` for `bpp == 4` when `previous` is non-empty.
    #[target_feature(enable = "msa")]
    pub(super) fn paeth_bpp4(previous: &[u8], current: &mut [u8]) {
        let n = current.len().min(previous.len()) & !3;
        let (p, c) = (previous.as_ptr(), current.as_mut_ptr());
        let mut i = 0usize;
        let mut a_bpp = [0u8; 4];
        let mut c_bpp = [0u8; 4];
        // SAFETY: `i + 16 <= n <= min(previous.len(), current.len())`.
        unsafe {
            let zero = __msa_ldi_b::<0>();
            let mask_ff: v16u8 = cast(__msa_ldi_h::<0xff>());
            let mut a: v8i16 = cast(zero);
            let mut prev_c: v8i16 = cast(zero);
            while i + 16 <= n {
                let cur_bytes = __msa_ld_b::<0>(c.add(i));
                let prev_bytes = __msa_ld_b::<0>(p.add(i) as *mut u8);
                let (packed, next_a, next_c) =
                    paeth4(a, prev_c, cur_bytes, prev_bytes, zero, mask_ff);
                __msa_st_b::<0>(packed, c.add(i));
                a = next_a;
                prev_c = next_c;
                i += 16;
            }
            if i > 0 {
                let ab = __msa_pckev_b(cast(a), cast(a));
                let cb = __msa_pckev_b(cast(prev_c), cast(prev_c));
                a_bpp = __msa_copy_u_w::<0>(cast(ab)).to_le_bytes();
                c_bpp = __msa_copy_u_w::<0>(cast(cb)).to_le_bytes();
            }
        }
        while i < n {
            let new_px = [
                current[i].wrapping_add(super::filter_paeth(a_bpp[0], previous[i], c_bpp[0])),
                current[i + 1].wrapping_add(super::filter_paeth(a_bpp[1], previous[i + 1], c_bpp[1])),
                current[i + 2].wrapping_add(super::filter_paeth(a_bpp[2], previous[i + 2], c_bpp[2])),
                current[i + 3].wrapping_add(super::filter_paeth(a_bpp[3], previous[i + 3], c_bpp[3])),
            ];
            current[i..i + 4].copy_from_slice(&new_px);
            a_bpp = new_px;
            c_bpp.copy_from_slice(&previous[i..i + 4]);
            i += 4;
        }
    }

    /// `Paeth` for `bpp == 3` when `previous` is non-empty.
    #[target_feature(enable = "msa")]
    pub(super) fn paeth_bpp3(previous: &[u8], current: &mut [u8]) {
        let min_len = current.len().min(previous.len());
        let n = (min_len / 3) * 3;
        let (p, c) = (previous.as_ptr(), current.as_mut_ptr());
        let mut i = 0usize;
        let mut a_bpp = [0u8; 4];
        let mut c_bpp = [0u8; 4];
        // SAFETY: `i + 16 <= min_len <= min(previous.len(), current.len())`, and
        // only 12 decoded bytes (`c + i .. c + i + 12`) are stored per group.
        unsafe {
            let zero = __msa_ldi_b::<0>();
            let mask_ff: v16u8 = cast(__msa_ldi_h::<0xff>());
            let expand = __msa_ld_b::<0>(RGB_TO_RGB0.0.as_ptr() as *mut u8);
            let compact = __msa_ld_b::<0>(RGB0_TO_RGB.0.as_ptr() as *mut u8);
            let k = load_rgb48_ctrls();
            let mut a: v8i16 = cast(zero);
            let mut prev_c: v8i16 = cast(zero);
            while i + 48 <= min_len {
                let cg = load_expand_rgb48(c.add(i), zero, &k);
                let pg = load_expand_rgb48(p.add(i), zero, &k);
                let mut out = [zero; 4];
                for m in 0..4 {
                    let (packed0, next_a, next_c) = paeth4(a, prev_c, cg[m], pg[m], zero, mask_ff);
                    out[m] = packed0;
                    a = next_a;
                    prev_c = next_c;
                }
                store_pack_rgb48(c.add(i), out, &k);
                i += 48;
            }
            while i + 16 <= min_len {
                let cur_raw = __msa_ld_b::<0>(c.add(i));
                let prev_raw = __msa_ld_b::<0>(p.add(i) as *mut u8);
                let cur_bytes = __msa_vshf_b(expand, zero, cur_raw);
                let prev_bytes = __msa_vshf_b(expand, zero, prev_raw);
                let (packed0, next_a, next_c) =
                    paeth4(a, prev_c, cur_bytes, prev_bytes, zero, mask_ff);
                let packed = __msa_vshf_b(compact, packed0, packed0);
                core::ptr::write_unaligned(c.add(i) as *mut u32, __msa_copy_u_w::<0>(cast(packed)));
                core::ptr::write_unaligned(c.add(i + 4) as *mut u32, __msa_copy_u_w::<1>(cast(packed)));
                core::ptr::write_unaligned(c.add(i + 8) as *mut u32, __msa_copy_u_w::<2>(cast(packed)));
                a = next_a;
                prev_c = next_c;
                i += 12;
            }
            if i > 0 {
                let ab = __msa_pckev_b(cast(a), cast(a));
                let cb = __msa_pckev_b(cast(prev_c), cast(prev_c));
                a_bpp = __msa_copy_u_w::<0>(cast(ab)).to_le_bytes();
                c_bpp = __msa_copy_u_w::<0>(cast(cb)).to_le_bytes();
            }
        }
        while i < n {
            let new_px = [
                current[i].wrapping_add(super::filter_paeth(a_bpp[0], previous[i], c_bpp[0])),
                current[i + 1].wrapping_add(super::filter_paeth(a_bpp[1], previous[i + 1], c_bpp[1])),
                current[i + 2].wrapping_add(super::filter_paeth(a_bpp[2], previous[i + 2], c_bpp[2])),
            ];
            current[i..i + 3].copy_from_slice(&new_px);
            a_bpp[..3].copy_from_slice(&new_px);
            c_bpp[..3].copy_from_slice(&previous[i..i + 3]);
            i += 3;
        }
    }
}

#[inline]
pub(super) fn up(previous: &[u8], current: &mut [u8]) -> bool {
    #[cfg(target_arch = "mips")]
    if msa() {
        // SAFETY: the kernel published HWCAP_MIPS_MSA for this process.
        unsafe { kernel::up(previous, current) };
        return true;
    }
    let _ = (previous, current);
    false
}

#[inline]
pub(super) fn sub_bpp3(current: &mut [u8]) -> bool {
    #[cfg(target_arch = "mips")]
    if msa() {
        // SAFETY: the kernel published HWCAP_MIPS_MSA for this process.
        unsafe { kernel::sub_bpp3(current) };
        return true;
    }
    let _ = current;
    false
}

#[inline]
pub(super) fn sub_bpp4(current: &mut [u8]) -> bool {
    #[cfg(target_arch = "mips")]
    if msa() {
        // SAFETY: the kernel published HWCAP_MIPS_MSA for this process.
        unsafe { kernel::sub_bpp4(current) };
        return true;
    }
    let _ = current;
    false
}

#[inline]
pub(super) fn avg_bpp3(previous: &[u8], current: &mut [u8]) -> bool {
    #[cfg(target_arch = "mips")]
    if msa() {
        // SAFETY: the kernel published HWCAP_MIPS_MSA for this process.
        unsafe { kernel::avg_bpp3(previous, current) };
        return true;
    }
    let _ = (previous, current);
    false
}

#[inline]
pub(super) fn avg_bpp4(previous: &[u8], current: &mut [u8]) -> bool {
    #[cfg(target_arch = "mips")]
    if msa() {
        // SAFETY: the kernel published HWCAP_MIPS_MSA for this process.
        unsafe { kernel::avg_bpp4(previous, current) };
        return true;
    }
    let _ = (previous, current);
    false
}

#[cfg(not(target_arch = "x86_64"))]
#[inline]
pub(super) fn paeth_bpp3(previous: &[u8], current: &mut [u8]) -> bool {
    #[cfg(target_arch = "mips")]
    if msa() {
        // SAFETY: the kernel published HWCAP_MIPS_MSA for this process.
        unsafe { kernel::paeth_bpp3(previous, current) };
        return true;
    }
    let _ = (previous, current);
    false
}

#[cfg(not(target_arch = "x86_64"))]
#[inline]
pub(super) fn paeth_bpp4(previous: &[u8], current: &mut [u8]) -> bool {
    #[cfg(target_arch = "mips")]
    if msa() {
        // SAFETY: the kernel published HWCAP_MIPS_MSA for this process.
        unsafe { kernel::paeth_bpp4(previous, current) };
        return true;
    }
    let _ = (previous, current);
    false
}

/// Scalar reference for `unfilter`, for checking MSA vs scalar equivalence on
/// target architecture (`png::q2::check`).
pub(crate) fn check(seed: u64, rounds: usize) -> Result<usize, String> {
    use super::{unfilter, RowFilter};
    use crate::common::BytesPerPixel;

    let mut state = seed | 1;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let edges = [0u8, 1, 127, 128, 254, 255];
    let lengths = [0usize, 1, 2, 3, 4, 5, 7, 11, 12, 15, 16, 17, 19, 31, 32, 33, 47, 48, 49, 51, 64, 95, 96, 97, 100, 360];
    let mut compared = 0usize;

    let prev_msa = msa();
    for &filter in &[RowFilter::Up, RowFilter::Sub, RowFilter::Avg, RowFilter::Paeth] {
        for &bpp in &[BytesPerPixel::Three, BytesPerPixel::Four] {
            for r in 0..rounds {
                let len = lengths[r % lengths.len()];
                let plen = if r % 11 == 0 {
                    0
                } else if r % 13 == 0 && len > 0 {
                    len - 1
                } else {
                    len
                };
                let make_buf = |n: usize, r: usize, next: &mut dyn FnMut() -> u64| -> Vec<u8> {
                    (0..n)
                        .map(|_| {
                            if r % 3 == 0 {
                                edges[(next() as usize) % edges.len()]
                            } else {
                                (next() >> 24) as u8
                            }
                        })
                        .collect()
                };
                let previous = make_buf(plen, r, &mut next);
                let current = make_buf(len, r + 1, &mut next);

                set_msa(Some(false));
                let mut scalar_out = current.clone();
                unfilter(filter, bpp, &previous, &mut scalar_out);

                set_msa(Some(true));
                let mut msa_out = current;
                unfilter(filter, bpp, &previous, &mut msa_out);

                if scalar_out != msa_out {
                    set_msa(if prev_msa { None } else { Some(false) });
                    return Err(format!(
                        "mismatch filter={filter:?} bpp={bpp:?} len={len} plen={plen} round={r}"
                    ));
                }
                compared += 1;
            }
        }
    }
    set_msa(if prev_msa { None } else { Some(false) });
    Ok(compared)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn q2msa_check_matches_scalar() {
        #[cfg(all(target_arch = "mips", not(q2_png_no_msa)))]
        assert!(msa(), "expected HWCAP_MIPS_MSA on MIPS test target");
        let compared = check(0x706e_675f_7132, 80).unwrap();
        assert_eq!(compared, 4 * 2 * 80);
    }
}
