//! MSA row accumulation for the exact Triangle resize (`gfx/resize.rs`, Q2 only).
//!
//! `acc[k] += f32(row[k]) * w` for 16 bytes per iteration: the bytes widen to
//! words in vector registers (`ilvr`/`ilvl` against zero), `ffint_u.w`
//! converts them exactly, then `fmul.w` and `fadd.w`, which round like the
//! scalar `mul.s` and `add.s` the portable loop compiles to. Lanes are
//! independent elements, so each element's sum keeps its tap order. The
//! weight moves to a vector register once per row.
//!
//! `--cfg q2_gfx_scalar` builds a Q2 binary that never enters this.

#[cfg(all(q2_eq_msa, not(q2_gfx_scalar)))]
mod kernel {
    use core::arch::mips::*;
    use core::mem::transmute as cast;

    /// Stores (`ACC == false`) or accumulates (`ACC == true`) the leading
    /// multiple of 16 elements of `row * w`; returns that count.
    #[target_feature(enable = "msa")]
    unsafe fn vertical_rgb<const ACC: bool>(acc: &mut [f32], row: &[u8], w: f32) -> usize {
        let n = acc.len().min(row.len()) & !15;
        let (a, r) = (acc.as_mut_ptr(), row.as_ptr());
        // SAFETY: `n` is no larger than either slice, which are borrowed for
        // the call (`acc` exclusively), so every 16-byte load from `r + i`
        // and 16-byte load/store at `a + i .. a + i + 16` floats with
        // `i + 16 <= n` stays inside them. MSA `ld`/`st` accept any byte
        // alignment. The intrinsics need MSA, which this function's target
        // feature and its caller's capability check provide.
        unsafe {
            let wv: v4f32 = cast(__msa_fill_w(w.to_bits() as i32));
            let zero = __msa_ldi_b::<0>();
            let z: v8i16 = cast(zero);
            let mut i = 0;
            while i < n {
                let bytes = __msa_ld_b::<0>(r.add(i) as *mut u8);
                let lo: v8i16 = cast(__msa_ilvr_b(zero, bytes));
                let hi: v8i16 = cast(__msa_ilvl_b(zero, bytes));
                let words: [v4u32; 4] = [cast(__msa_ilvr_h(z, lo)), cast(__msa_ilvl_h(z, lo)),
                                         cast(__msa_ilvr_h(z, hi)), cast(__msa_ilvl_h(z, hi))];
                let p = a.add(i) as *mut u8;
                let v0 = __msa_fmul_w(__msa_ffint_u_w(words[0]), wv);
                let v1 = __msa_fmul_w(__msa_ffint_u_w(words[1]), wv);
                let v2 = __msa_fmul_w(__msa_ffint_u_w(words[2]), wv);
                let v3 = __msa_fmul_w(__msa_ffint_u_w(words[3]), wv);
                if ACC {
                    let s0: v4f32 = cast(__msa_ld_w::<0>(p));
                    let s1: v4f32 = cast(__msa_ld_w::<16>(p));
                    let s2: v4f32 = cast(__msa_ld_w::<32>(p));
                    let s3: v4f32 = cast(__msa_ld_w::<48>(p));
                    __msa_st_w::<0>(cast(__msa_fadd_w(s0, v0)), p);
                    __msa_st_w::<16>(cast(__msa_fadd_w(s1, v1)), p);
                    __msa_st_w::<32>(cast(__msa_fadd_w(s2, v2)), p);
                    __msa_st_w::<48>(cast(__msa_fadd_w(s3, v3)), p);
                } else {
                    __msa_st_w::<0>(cast(v0), p);
                    __msa_st_w::<16>(cast(v1), p);
                    __msa_st_w::<32>(cast(v2), p);
                    __msa_st_w::<48>(cast(v3), p);
                }
                i += 16;
            }
        }
        n
    }

    /// Accumulates the leading multiple of 16 elements; returns that count.
    #[target_feature(enable = "msa")]
    pub(super) fn accumulate(acc: &mut [f32], row: &[u8], w: f32) -> usize {
        // SAFETY: MSA comes from target_feature.
        unsafe { vertical_rgb::<true>(acc, row, w) }
    }

    /// Stores the leading multiple of 16 elements directly (`tap 0`).
    #[target_feature(enable = "msa")]
    pub(super) fn store(acc: &mut [f32], row: &[u8], w: f32) -> usize {
        // SAFETY: MSA comes from target_feature.
        unsafe { vertical_rgb::<false>(acc, row, w) }
    }

    static RGBA_TO_RGB: [i8; 16] = [0, 1, 2, 4, 5, 6, 8, 9, 10, 12, 13, 14, 15, 15, 15, 15];

    /// Stores (`ACC == false`) or accumulates (`ACC == true`) leading 4-pixel
    /// RGBA groups (16 source bytes -> 12 RGB f32s). Returns `(acc_done, row_done)`.
    #[target_feature(enable = "msa")]
    unsafe fn vertical_rgba<const ACC: bool>(acc: &mut [f32], row: &[u8], w: f32) -> (usize, usize) {
        let groups = (acc.len() / 12).min(row.len() / 16);
        let (a, r) = (acc.as_mut_ptr(), row.as_ptr());
        // SAFETY: `groups * 12 <= acc.len()` and `groups * 16 <= row.len()`, so
        // every 16-byte load from `r + ri` and three 16-byte loads/stores in
        // `a + ai .. a + ai + 12` floats stay strictly in bounds.
        unsafe {
            let wv: v4f32 = cast(__msa_fill_w(w.to_bits() as i32));
            let zero = __msa_ldi_b::<0>();
            let z: v8i16 = cast(zero);
            let shf = __msa_ld_b::<0>(RGBA_TO_RGB.as_ptr() as *mut u8);
            let (mut ai, mut ri, mut g) = (0usize, 0usize, 0usize);
            while g < groups {
                let bytes = __msa_ld_b::<0>(r.add(ri) as *mut u8);
                let rgb12 = __msa_vshf_b(shf, bytes, bytes);
                let lo: v8i16 = cast(__msa_ilvr_b(zero, rgb12));
                let hi: v8i16 = cast(__msa_ilvl_b(zero, rgb12));
                let w0: v4u32 = cast(__msa_ilvr_h(z, lo));
                let w1: v4u32 = cast(__msa_ilvl_h(z, lo));
                let w2: v4u32 = cast(__msa_ilvr_h(z, hi));
                let p = a.add(ai) as *mut u8;
                let v0 = __msa_fmul_w(__msa_ffint_u_w(w0), wv);
                let v1 = __msa_fmul_w(__msa_ffint_u_w(w1), wv);
                let v2 = __msa_fmul_w(__msa_ffint_u_w(w2), wv);
                if ACC {
                    let s0: v4f32 = cast(__msa_ld_w::<0>(p));
                    let s1: v4f32 = cast(__msa_ld_w::<16>(p));
                    let s2: v4f32 = cast(__msa_ld_w::<32>(p));
                    __msa_st_w::<0>(cast(__msa_fadd_w(s0, v0)), p);
                    __msa_st_w::<16>(cast(__msa_fadd_w(s1, v1)), p);
                    __msa_st_w::<32>(cast(__msa_fadd_w(s2, v2)), p);
                } else {
                    __msa_st_w::<0>(cast(v0), p);
                    __msa_st_w::<16>(cast(v1), p);
                    __msa_st_w::<32>(cast(v2), p);
                }
                ai += 12;
                ri += 16;
                g += 1;
            }
            (ai, ri)
        }
    }

    /// Accumulates leading 4-pixel RGBA groups.
    #[target_feature(enable = "msa")]
    pub(super) fn accumulate_rgba(acc: &mut [f32], row: &[u8], w: f32) -> (usize, usize) {
        // SAFETY: MSA comes from target_feature.
        unsafe { vertical_rgba::<true>(acc, row, w) }
    }

    /// Stores leading 4-pixel RGBA groups directly (`tap 0`).
    #[target_feature(enable = "msa")]
    pub(super) fn store_rgba(acc: &mut [f32], row: &[u8], w: f32) -> (usize, usize) {
        // SAFETY: MSA comes from target_feature.
        unsafe { vertical_rgba::<false>(acc, row, w) }
    }

    /// Horizontal Triangle resampling of one RGB f32 row to packed RGB u8s.
    /// Processes `[R, G, B, _]` per output pixel in strictly ascending tap
    /// order so the result matches scalar `fadd.w`/`fmul.w` bit-for-bit.
    #[target_feature(enable = "msa")]
    pub(super) fn horizontal_rgb(
        acc: &[f32],
        spans: &[(u32, u32, u32)],
        weights: &[f32],
        dst: &mut [u8],
    ) -> bool {
        let Some(need_dst) = spans.len().checked_mul(3) else { return false };
        if dst.len() < need_dst {
            return false;
        }
        for &(left_off, w_off, len) in spans {
            if len == 0 {
                continue;
            }
            let Some(last_pix) = (len as usize).checked_sub(1).and_then(|d| d.checked_mul(3)) else {
                return false;
            };
            let Some(acc_need) = (left_off as usize).checked_add(last_pix).and_then(|v| v.checked_add(4)) else {
                return false;
            };
            let Some(w_need) = (w_off as usize).checked_add(len as usize).and_then(|v| v.checked_add(4)) else {
                return false;
            };
            if acc_need > acc.len() || w_need > weights.len() {
                return false;
            }
        }

        let (acc_ptr, weights_ptr, dst_ptr) = (acc.as_ptr(), weights.as_ptr(), dst.as_mut_ptr());
        // SAFETY: The precondition loop verified that for every span with `len > 0`,
        // `acc[left_off .. left_off + (len - 1)*3 + 4]` and
        // `weights[w_off .. w_off + len + 4]` are inside their respective slices, and
        // `dst[..spans.len() * 3]` is valid for writes. Every 16-byte `ld.w` reads
        // either at `p + k*3` (`k <= len - 1`, max 4 floats) or `wp + k` (`k < len`,
        // max 4 floats).
        unsafe {
            let zero: v4f32 = cast(__msa_ldi_w::<0>());
            let half: v4f32 = cast(__msa_fill_w(0.5f32.to_bits() as i32));
            let max255: v4f32 = cast(__msa_fill_w(255.0f32.to_bits() as i32));
            for (outx, &(left_off, w_off, len)) in spans.iter().enumerate() {
                let mut sum = zero;
                let mut p = acc_ptr.add(left_off as usize);
                let mut wp = weights_ptr.add(w_off as usize);
                let mut k = 0usize;
                let n = len as usize;
                while k + 4 <= n {
                    let w4 = __msa_ld_w::<0>(wp.add(k) as *mut u8);
                    let p0: v4f32 = cast(__msa_ld_w::<0>(p as *mut u8));
                    let p1: v4f32 = cast(__msa_ld_w::<12>(p as *mut u8));
                    let p2: v4f32 = cast(__msa_ld_w::<24>(p as *mut u8));
                    let p3: v4f32 = cast(__msa_ld_w::<36>(p as *mut u8));
                    sum = __msa_fadd_w(sum, __msa_fmul_w(p0, cast(__msa_splati_w::<0>(w4))));
                    sum = __msa_fadd_w(sum, __msa_fmul_w(p1, cast(__msa_splati_w::<1>(w4))));
                    sum = __msa_fadd_w(sum, __msa_fmul_w(p2, cast(__msa_splati_w::<2>(w4))));
                    sum = __msa_fadd_w(sum, __msa_fmul_w(p3, cast(__msa_splati_w::<3>(w4))));
                    p = p.add(12);
                    k += 4;
                }
                if k < n {
                    let w4 = __msa_ld_w::<0>(wp.add(k) as *mut u8);
                    let rem = n - k;
                    let p0: v4f32 = cast(__msa_ld_w::<0>(p as *mut u8));
                    sum = __msa_fadd_w(sum, __msa_fmul_w(p0, cast(__msa_splati_w::<0>(w4))));
                    if rem >= 2 {
                        let p1: v4f32 = cast(__msa_ld_w::<12>(p as *mut u8));
                        sum = __msa_fadd_w(sum, __msa_fmul_w(p1, cast(__msa_splati_w::<1>(w4))));
                        if rem >= 3 {
                            let p2: v4f32 = cast(__msa_ld_w::<24>(p as *mut u8));
                            sum = __msa_fadd_w(sum, __msa_fmul_w(p2, cast(__msa_splati_w::<2>(w4))));
                        }
                    }
                }
                let ge_half = __msa_fcle_w(half, sum);
                let clamped: v4f32 = cast(__msa_and_v(cast(__msa_fmin_w(sum, max255)), cast(ge_half)));
                let u32s: v4u32 = __msa_ftrunc_u_w(__msa_fadd_w(clamped, half));
                let u16s = __msa_pckev_h(cast(u32s), cast(u32s));
                let u8s = __msa_pckev_b(cast(u16s), cast(u16s));
                let rgb = __msa_copy_u_w::<0>(cast(u8s));
                let d = dst_ptr.add(outx * 3);
                *d = rgb as u8;
                *d.add(1) = (rgb >> 8) as u8;
                *d.add(2) = (rgb >> 16) as u8;
            }
        }
        true
    }
}

/// Leading RGB elements accumulated with MSA: a multiple of 16, or zero
/// without MSA (the caller finishes with the scalar loop).
#[cfg(all(q2_eq_msa, not(q2_gfx_scalar)))]
pub(crate) fn accumulate_rgb(acc: &mut [f32], row: &[u8], w: f32) -> usize {
    if !crate::gfx_msa::available() { return 0; }
    // SAFETY: the kernel published MSA for this process, which is all
    // `kernel::accumulate` requires of its caller.
    unsafe { kernel::accumulate(acc, row, w) }
}

/// Leading RGB elements stored directly (`tap 0`) with MSA: a multiple of 16,
/// or zero without MSA.
#[cfg(all(q2_eq_msa, not(q2_gfx_scalar)))]
pub(crate) fn store_rgb(acc: &mut [f32], row: &[u8], w: f32) -> usize {
    if !crate::gfx_msa::available() { return 0; }
    // SAFETY: the kernel published MSA for this process.
    unsafe { kernel::store(acc, row, w) }
}

/// Leading RGBA pixels accumulated as RGB floats with MSA (`(acc_done, row_done)`).
#[cfg(all(q2_eq_msa, not(q2_gfx_scalar)))]
pub(crate) fn accumulate_rgba(acc: &mut [f32], row: &[u8], w: f32) -> (usize, usize) {
    if !crate::gfx_msa::available() { return (0, 0); }
    // SAFETY: the kernel published MSA for this process.
    unsafe { kernel::accumulate_rgba(acc, row, w) }
}

/// Leading RGBA pixels stored directly (`tap 0`) as RGB floats with MSA.
#[cfg(all(q2_eq_msa, not(q2_gfx_scalar)))]
pub(crate) fn store_rgba(acc: &mut [f32], row: &[u8], w: f32) -> (usize, usize) {
    if !crate::gfx_msa::available() { return (0, 0); }
    // SAFETY: the kernel published MSA for this process.
    unsafe { kernel::store_rgba(acc, row, w) }
}

/// Horizontal resampling of one vertical-pass row using MSA. Returns `false`
/// without MSA (or if preconditions fail); the caller falls back to scalar.
#[cfg(all(q2_eq_msa, not(q2_gfx_scalar)))]
pub(crate) fn horizontal_rgb(
    acc: &[f32],
    spans: &[(u32, u32, u32)],
    weights: &[f32],
    dst: &mut [u8],
) -> bool {
    if !crate::gfx_msa::available() { return false; }
    // SAFETY: the kernel published MSA for this process.
    unsafe { kernel::horizontal_rgb(acc, spans, weights, dst) }
}

#[cfg(not(all(q2_eq_msa, not(q2_gfx_scalar))))]
pub(crate) fn accumulate_rgb(_: &mut [f32], _: &[u8], _: f32) -> usize { 0 }

#[cfg(not(all(q2_eq_msa, not(q2_gfx_scalar))))]
pub(crate) fn store_rgb(_: &mut [f32], _: &[u8], _: f32) -> usize { 0 }

#[cfg(not(all(q2_eq_msa, not(q2_gfx_scalar))))]
pub(crate) fn accumulate_rgba(_: &mut [f32], _: &[u8], _: f32) -> (usize, usize) { (0, 0) }

#[cfg(not(all(q2_eq_msa, not(q2_gfx_scalar))))]
pub(crate) fn store_rgba(_: &mut [f32], _: &[u8], _: f32) -> (usize, usize) { (0, 0) }

#[cfg(not(all(q2_eq_msa, not(q2_gfx_scalar))))]
pub(crate) fn horizontal_rgb(_: &[f32], _: &[(u32, u32, u32)], _: &[f32], _: &mut [u8]) -> bool { false }
