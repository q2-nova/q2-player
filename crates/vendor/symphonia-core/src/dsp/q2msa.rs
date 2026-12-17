// [q2 patch] This file is not part of upstream symphonia-core (README.q2.md).

//! MSA (MIPS SIMD, 128-bit) kernels for FFT and IMDCT on Q2's X2000.
//!
//! Uses only IEEE-754 non-contracted `fmul.w`, `fadd.w` and `fsub.w` in exact
//! scalar operation order, keeping output bit-for-bit identical (`to_bits()`)
//! to the portable Rust FFT and `no_simd::Imdct` across all tested sizes.
//!
//! Active only on Linux MIPS when `getauxval(AT_HWCAP)` advertises
//! `HWCAP_MIPS_MSA` (and `set_msa` has not turned it off, and
//! `--cfg q2_dsp_no_msa` is not set).

use core::sync::atomic::{AtomicU8, Ordering};

use super::complex::Complex;

/// 0: not looked up; 1: scalar; 2: MSA.
static MSA: AtomicU8 = AtomicU8::new(0);

/// Whether the DSP kernels use MSA: on MIPS when the kernel publishes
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

#[cfg(all(target_arch = "mips", target_os = "linux", not(q2_dsp_no_msa)))]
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

#[cfg(not(all(target_arch = "mips", target_os = "linux", not(q2_dsp_no_msa))))]
fn detect() -> bool {
    false
}

#[cfg(target_arch = "mips")]
mod kernel {
    use core::arch::mips::*;
    use core::f32::consts::FRAC_1_SQRT_2;
    use core::mem::transmute as cast;

    use crate::dsp::complex::Complex;

    #[repr(C, align(16))]
    struct Mask([u32; 4]);

    #[repr(C, align(16))]
    struct Twiddles2([Complex; 2]);

    #[repr(C, align(16))]
    struct Twiddles16([Complex; 16]);

    static SIGN_EVEN: Mask = Mask([0x8000_0000, 0, 0x8000_0000, 0]);
    static SIGN_ODD: Mask = Mask([0, 0x8000_0000, 0, 0x8000_0000]);
    static SIGN_ALL: Mask = Mask([0x8000_0000; 4]);
    static SIGN_LANE3: Mask = Mask([0, 0, 0, 0x8000_0000]);

    static W8: [Twiddles2; 2] = [
        Twiddles2([
            Complex { re: 1.0, im: 0.0 },
            Complex { re: FRAC_1_SQRT_2, im: -FRAC_1_SQRT_2 },
        ]),
        Twiddles2([
            Complex { re: 0.0, im: -1.0 },
            Complex { re: -FRAC_1_SQRT_2, im: -FRAC_1_SQRT_2 },
        ]),
    ];

    static W16: [Twiddles2; 4] = [
        Twiddles2([
            Complex { re: 1.0, im: 0.0 },
            Complex { re: 0.92387953251128675613, im: -0.38268343236508977173 },
        ]),
        Twiddles2([
            Complex { re: FRAC_1_SQRT_2, im: -FRAC_1_SQRT_2 },
            Complex { re: 0.38268343236508977173, im: -0.92387953236508977173 },
        ]),
        Twiddles2([
            Complex { re: 0.0, im: -1.0 },
            Complex { re: -0.38268343236508977173, im: -0.92387953236508977173 },
        ]),
        Twiddles2([
            Complex { re: -FRAC_1_SQRT_2, im: -FRAC_1_SQRT_2 },
            Complex { re: -0.92387953251128675613, im: -0.38268343236508977173 },
        ]),
    ];

    static W32: Twiddles16 = Twiddles16([
        Complex { re: 1.0, im: 0.0 },
        Complex { re: 0.98078528040323044913, im: -0.19509032201612826785 },
        Complex { re: 0.92387953251128675613, im: -0.38268343236508977173 },
        Complex { re: 0.83146961230254523708, im: -0.55557023301960222474 },
        Complex { re: FRAC_1_SQRT_2, im: -FRAC_1_SQRT_2 },
        Complex { re: 0.55557023301960222474, im: -0.83146961230254523708 },
        Complex { re: 0.38268343236508977173, im: -0.92387953251128675613 },
        Complex { re: 0.19509032201612826785, im: -0.98078528040323044913 },
        Complex { re: 0.0, im: -1.0 },
        Complex { re: -0.19509032201612826785, im: -0.98078528040323044913 },
        Complex { re: -0.38268343236508977173, im: -0.92387953251128675613 },
        Complex { re: -0.55557023301960222474, im: -0.83146961230254523708 },
        Complex { re: -FRAC_1_SQRT_2, im: -FRAC_1_SQRT_2 },
        Complex { re: -0.83146961230254523708, im: -0.55557023301960222474 },
        Complex { re: -0.92387953251128675613, im: -0.38268343236508977173 },
        Complex { re: -0.98078528040323044913, im: -0.19509032201612826785 },
    ]);

    #[target_feature(enable = "msa")]
    #[inline]
    fn load_mask(m: &Mask) -> v16u8 {
        // SAFETY: `m` is 16-byte aligned static data.
        unsafe { cast(__msa_ld_w::<0>(m.0.as_ptr() as *mut u8)) }
    }

    #[target_feature(enable = "msa")]
    #[inline]
    fn load_f4(p: *const Complex) -> v4f32 {
        // SAFETY: Caller guarantees `p` is readable for 16 bytes.
        unsafe { cast(__msa_ld_w::<0>(p as *mut u8)) }
    }

    #[target_feature(enable = "msa")]
    #[inline]
    unsafe fn store_f4(p: *mut Complex, v: v4f32) {
        // SAFETY: Caller guarantees `p` is writable for 16 bytes.
        unsafe { __msa_st_w::<0>(cast(v), p as *mut u8) }
    }

    /// Two complex multiplications `(a0*b0, a1*b1)` in IEEE-754 order.
    #[target_feature(enable = "msa")]
    #[inline]
    fn cmul(a: v4f32, b: v4f32, sign_even: v16u8) -> v4f32 {
        // SAFETY: register-only; MSA comes from target_feature.
        unsafe {
            let a_re: v4f32 = cast(__msa_shf_w::<0xA0>(cast(a)));
            let a_im: v4f32 = cast(__msa_shf_w::<0xF5>(cast(a)));
            let b_sw: v4f32 = cast(__msa_shf_w::<0xB1>(cast(b)));
            let t0 = __msa_fmul_w(a_re, b);
            let t1 = __msa_fmul_w(a_im, b_sw);
            let t1s: v4f32 = cast(__msa_xor_v(cast(t1), sign_even));
            __msa_fadd_w(t0, t1s)
        }
    }

    /// Low complex unchanged, high complex taken from `hi_src` (`[a.0, hi_src.1]`).
    #[target_feature(enable = "msa")]
    #[inline]
    fn blend_lo_hi(lo_src: v4f32, hi_src: v4f32) -> v4f32 {
        // SAFETY: register-only; MSA comes from target_feature.
        unsafe {
            let hi = __msa_ilvl_d(cast(hi_src), cast(hi_src));
            cast(__msa_ilvr_d(hi, cast(lo_src)))
        }
    }

    /// Rotate low complex by `-i`: `[c0.re, c0.im] -> [c0.im, -c0.re]`, keeping
    /// exact sign bits, then blend with high complex of `twiddled`.
    #[target_feature(enable = "msa")]
    #[inline]
    fn rot_lo_blend_hi(orig: v4f32, twiddled: v4f32, sign_odd: v16u8) -> v4f32 {
        // SAFETY: register-only; MSA comes from target_feature.
        unsafe {
            let sw = __msa_shf_w::<0xB1>(cast(orig));
            let rot: v4f32 = cast(__msa_xor_v(cast(sw), sign_odd));
            blend_lo_hi(rot, twiddled)
        }
    }

    /// Two 2-complex vectors `([x0, x1], [x2, x3])` -> FFT-4 in registers.
    #[target_feature(enable = "msa")]
    #[inline]
    fn fft4_vecs(v01: v4f32, v23: v4f32, sign_lane3: v16u8) -> (v4f32, v4f32) {
        // SAFETY: register-only; MSA comes from target_feature.
        unsafe {
            let a: v4f32 = cast(__msa_ilvr_d(cast(v23), cast(v01)));
            let b: v4f32 = cast(__msa_ilvl_d(cast(v23), cast(v01)));
            let s = __msa_fadd_w(a, b);
            let d = __msa_fsub_w(a, b);
            let d_rot: v4f32 = cast(__msa_xor_v(cast(__msa_shf_w::<0xB4>(cast(d))), sign_lane3));
            let e: v4f32 = cast(__msa_ilvr_d(cast(d_rot), cast(s)));
            let o: v4f32 = cast(__msa_ilvl_d(cast(d_rot), cast(s)));
            (__msa_fadd_w(e, o), __msa_fsub_w(e, o))
        }
    }

    #[target_feature(enable = "msa")]
    #[inline]
    fn fft8_vecs(
        v: [v4f32; 4],
        sign_even: v16u8,
        sign_odd: v16u8,
        sign_lane3: v16u8,
    ) -> [v4f32; 4] {
        // SAFETY: register-only + static table read; MSA comes from target_feature.
        unsafe {
            let (x0_0, x0_1) = fft4_vecs(v[0], v[1], sign_lane3);
            let (x1_0, x1_1) = fft4_vecs(v[2], v[3], sign_lane3);
            let w0 = load_f4(W8[0].0.as_ptr());
            let w1 = load_f4(W8[1].0.as_ptr());
            let t0 = cmul(x1_0, w0, sign_even);
            let x1p0 = blend_lo_hi(x1_0, t0);
            let t1 = cmul(x1_1, w1, sign_even);
            let x1p1 = rot_lo_blend_hi(x1_1, t1, sign_odd);
            [
                __msa_fadd_w(x0_0, x1p0),
                __msa_fadd_w(x0_1, x1p1),
                __msa_fsub_w(x0_0, x1p0),
                __msa_fsub_w(x0_1, x1p1),
            ]
        }
    }

    #[target_feature(enable = "msa")]
    #[inline]
    fn fft16_vecs(
        v: [v4f32; 8],
        sign_even: v16u8,
        sign_odd: v16u8,
        sign_lane3: v16u8,
    ) -> [v4f32; 8] {
        // SAFETY: register-only + static table read; MSA comes from target_feature.
        unsafe {
            let x0 = fft8_vecs([v[0], v[1], v[2], v[3]], sign_even, sign_odd, sign_lane3);
            let x1 = fft8_vecs([v[4], v[5], v[6], v[7]], sign_even, sign_odd, sign_lane3);
            let t0 = cmul(x1[0], load_f4(W16[0].0.as_ptr()), sign_even);
            let x1p0 = blend_lo_hi(x1[0], t0);
            let x1p1 = cmul(x1[1], load_f4(W16[1].0.as_ptr()), sign_even);
            let t2 = cmul(x1[2], load_f4(W16[2].0.as_ptr()), sign_even);
            let x1p2 = rot_lo_blend_hi(x1[2], t2, sign_odd);
            let x1p3 = cmul(x1[3], load_f4(W16[3].0.as_ptr()), sign_even);
            [
                __msa_fadd_w(x0[0], x1p0),
                __msa_fadd_w(x0[1], x1p1),
                __msa_fadd_w(x0[2], x1p2),
                __msa_fadd_w(x0[3], x1p3),
                __msa_fsub_w(x0[0], x1p0),
                __msa_fsub_w(x0[1], x1p1),
                __msa_fsub_w(x0[2], x1p2),
                __msa_fsub_w(x0[3], x1p3),
            ]
        }
    }

    #[target_feature(enable = "msa")]
    fn fft32_msa(x: &mut [Complex]) {
        debug_assert_eq!(x.len(), 32);
        let sign_even = load_mask(&SIGN_EVEN);
        let sign_odd = load_mask(&SIGN_ODD);
        let sign_lane3 = load_mask(&SIGN_LANE3);
        let xp = x.as_mut_ptr();
        // SAFETY: `x.len() == 32`.
        unsafe {
            let mut v0 = [load_f4(xp); 8];
            let mut v1 = [load_f4(xp); 8];
            for k in 0..8 {
                v0[k] = load_f4(xp.add(2 * k));
                v1[k] = load_f4(xp.add(16 + 2 * k));
            }
            let x0 = fft16_vecs(v0, sign_even, sign_odd, sign_lane3);
            let x1 = fft16_vecs(v1, sign_even, sign_odd, sign_lane3);
            let wptr = W32.0.as_ptr();
            let t0 = cmul(x1[0], load_f4(wptr), sign_even);
            let x1p0 = blend_lo_hi(x1[0], t0);
            let x1p1 = cmul(x1[1], load_f4(wptr.add(2)), sign_even);
            let x1p2 = cmul(x1[2], load_f4(wptr.add(4)), sign_even);
            let x1p3 = cmul(x1[3], load_f4(wptr.add(6)), sign_even);
            let t4 = cmul(x1[4], load_f4(wptr.add(8)), sign_even);
            let x1p4 = rot_lo_blend_hi(x1[4], t4, sign_odd);
            let x1p5 = cmul(x1[5], load_f4(wptr.add(10)), sign_even);
            let x1p6 = cmul(x1[6], load_f4(wptr.add(12)), sign_even);
            let x1p7 = cmul(x1[7], load_f4(wptr.add(14)), sign_even);
            let x1p = [x1p0, x1p1, x1p2, x1p3, x1p4, x1p5, x1p6, x1p7];
            for k in 0..8 {
                store_f4(xp.add(2 * k), __msa_fadd_w(x0[k], x1p[k]));
                store_f4(xp.add(16 + 2 * k), __msa_fsub_w(x0[k], x1p[k]));
            }
        }
    }

    #[target_feature(enable = "msa")]
    pub(super) fn transform(x: &mut [Complex]) {
        let n = x.len();
        debug_assert!(n >= 32 && n.is_power_of_two());
        let mut off = 0usize;
        while off < n {
            fft32_msa(&mut x[off..off + 32]);
            off += 32;
        }
        let sign_even = load_mask(&SIGN_EVEN);
        let xp = x.as_mut_ptr();
        let mut size = 64usize;
        while size <= n {
            let half = size >> 1;
            let twiddle = crate::dsp::fft::fft_twiddle_factors(size);
            debug_assert!(twiddle.len() >= half && half % 2 == 0);
            let wp_base = twiddle.as_ptr();
            let mut base = 0usize;
            while base < n {
                // SAFETY: `base + size <= n`, `half = size >> 1` is even, `twiddle.len() >= half`.
                unsafe {
                    let mut ep = xp.add(base);
                    let mut op = ep.add(half);
                    let mut wp = wp_base;
                    let end = op;
                    while ep < end {
                        let e = load_f4(ep);
                        let o = load_f4(op);
                        let w = load_f4(wp);
                        let q = cmul(o, w, sign_even);
                        store_f4(ep, __msa_fadd_w(e, q));
                        store_f4(op, __msa_fsub_w(e, q));
                        ep = ep.add(2);
                        op = op.add(2);
                        wp = wp.add(2);
                    }
                }
                base += size;
            }
            size <<= 1;
        }
    }

    #[target_feature(enable = "msa")]
    pub(super) fn imdct(
        spec: &[f32],
        twiddle: &[Complex],
        fft_in: &mut [Complex],
        fft_out: &mut [Complex],
        out: &mut [f32],
        fft_run: fn(&[u16], &[Complex], &mut [Complex]),
        perm: &[u16],
    ) {
        let n2 = twiddle.len();
        let n = n2 << 1;
        let n4 = n2 >> 1;
        debug_assert_eq!(spec.len(), n);
        debug_assert_eq!(fft_in.len(), n2);
        debug_assert_eq!(fft_out.len(), n2);
        debug_assert_eq!(out.len(), 2 * n);
        debug_assert!(n4 >= 2 && n4 % 2 == 0);

        let sign_even = load_mask(&SIGN_EVEN);
        let sign_odd = load_mask(&SIGN_ODD);
        let sign_all = load_mask(&SIGN_ALL);

        // Pre-FFT twiddling (2 complex outputs per iteration).
        let (sp, wp, ip) = (spec.as_ptr(), twiddle.as_ptr(), fft_in.as_mut_ptr());
        let mut i = 0usize;
        // SAFETY: `i` advances by 2 across `0..n2` (`n2` even, `spec.len() == 2*n2`).
        // `2*i + 4 <= n` and `n - 4 - 2*i >= 0` stay inside `spec`.
        unsafe {
            while i < n2 {
                let s_fwd = __msa_ld_w::<0>(sp.add(2 * i) as *mut u8);
                let s_rev = __msa_ld_w::<0>(sp.add(n - 4 - 2 * i) as *mut u8);
                let even: v4f32 = cast(__msa_shf_w::<0xA0>(s_fwd));
                let odd: v4f32 = cast(__msa_xor_v(cast(__msa_shf_w::<0x5F>(s_rev)), sign_all));
                let w = load_f4(wp.add(i));
                let w_sw: v4f32 = cast(__msa_shf_w::<0xB1>(cast(w)));
                let t0 = __msa_fmul_w(odd, w_sw);
                let t1: v4f32 = cast(__msa_xor_v(cast(__msa_fmul_w(even, w)), sign_even));
                store_f4(ip.add(i), __msa_fadd_w(t0, t1));
                i += 2;
            }
        }

        if n2 >= 32 {
            for (&p, dst) in perm.iter().zip(fft_out.iter_mut()) {
                *dst = fft_in[usize::from(p)];
            }
            transform(fft_out);
        } else {
            fft_run(perm, fft_in, fft_out);
        }

        // Post-FFT twiddling + 4-quadrant mirror scatter in a single fused pass.
        let (vec0, rest) = out.split_at_mut(n2);
        let (vec1, rest) = rest.split_at_mut(n2);
        let (vec2, vec3) = rest.split_at_mut(n2);
        let (op, wp) = (fft_out.as_ptr(), twiddle.as_ptr());
        let (v0p, v1p, v2p, v3p) = (vec0.as_mut_ptr(), vec1.as_mut_ptr(), vec2.as_mut_ptr(), vec3.as_mut_ptr());
        let mut i = 0usize;
        // SAFETY: `i` advances by 2 across `0..n4` (`n4` even). `j = n4 - 2 - i` stays
        // in `0..n4 - 1`, `n4 + j` reads `fft_out[n4..n2]` and `twiddle[n4..n2]`, and
        // `2*i`, `2*j` write 4 floats inside each `n2`-float output quadrant.
        unsafe {
            while i < n4 {
                let j = n4 - 2 - i;
                let x_lo: v4f32 = cast(__msa_xor_v(cast(load_f4(op.add(i))), sign_odd));
                let w_lo = load_f4(wp.add(i));
                let v_lo = cmul(w_lo, x_lo, sign_even);

                let x_hi: v4f32 = cast(__msa_xor_v(cast(load_f4(op.add(n4 + j))), sign_odd));
                let w_hi = load_f4(wp.add(n4 + j));
                let v_hi = cmul(w_hi, x_hi, sign_even);

                let v_hi_rev = __msa_shf_w::<0x1B>(cast(v_hi));
                let v3 = __msa_shf_w::<0xD8>(__msa_pckev_w(v_hi_rev, cast(v_lo)));
                let v1 = __msa_shf_w::<0xD8>(__msa_pckod_w(v_hi_rev, cast(v_lo)));
                let v2 = __msa_shf_w::<0x1B>(v3);
                let v0: v16i8 = cast(__msa_xor_v(cast(__msa_shf_w::<0x1B>(v1)), sign_all));

                __msa_st_w::<0>(cast(v0), v0p.add(2 * j) as *mut u8);
                __msa_st_w::<0>(v1, v1p.add(2 * i) as *mut u8);
                __msa_st_w::<0>(v2, v2p.add(2 * j) as *mut u8);
                __msa_st_w::<0>(v3, v3p.add(2 * i) as *mut u8);
                i += 2;
            }
        }
    }
}

#[inline]
pub(crate) fn transform(x: &mut [Complex]) -> bool {
    #[cfg(target_arch = "mips")]
    if x.len() >= 32 && x.len().is_power_of_two() && msa() {
        // SAFETY: the kernel published HWCAP_MIPS_MSA for this process.
        unsafe { kernel::transform(x) };
        return true;
    }
    let _ = x;
    false
}

#[inline]
pub(crate) fn imdct(
    spec: &[f32],
    twiddle: &[Complex],
    fft_in: &mut [Complex],
    fft_out: &mut [Complex],
    out: &mut [f32],
    fft_run: fn(&[u16], &[Complex], &mut [Complex]),
    perm: &[u16],
) -> bool {
    let n2 = twiddle.len();
    #[cfg(target_arch = "mips")]
    if n2 >= 4
        && n2.is_power_of_two()
        && spec.len() == n2 * 2
        && fft_in.len() == n2
        && fft_out.len() == n2
        && out.len() == n2 * 4
        && perm.len() == n2
        && msa()
    {
        // SAFETY: the kernel published HWCAP_MIPS_MSA for this process and all slice lengths match.
        unsafe { kernel::imdct(spec, twiddle, fft_in, fft_out, out, fft_run, perm) };
        return true;
    }
    let _ = (spec, twiddle, fft_in, fft_out, out, fft_run, perm, n2);
    false
}

/// Compares MSA FFT (`32..=1024`) and IMDCT (`32..=2048`) bit-for-bit against
/// scalar (`symphonia_core::q2::check_dsp`).
pub(crate) fn check_dsp() -> Result<usize, String> {
    use super::fft::Fft;
    use super::mdct::Imdct;

    let prev = msa();
    let mut checked = 0usize;

    let gen_complex = |n: usize, seed: u64| -> Vec<Complex> {
        let mut s = seed | 1;
        let mut next = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s
        };
        let special = [0.0f32, -0.0f32, 1.0, -1.0, 0.5, -0.25];
        (0..n)
            .map(|i| {
                if i < special.len() {
                    Complex::new(special[i], special[(i + 1) % special.len()])
                } else {
                    let re = ((next() as i32) >> 16) as f32 * 0.001;
                    let im = ((next() as i32) >> 16) as f32 * 0.001;
                    Complex::new(re, im)
                }
            })
            .collect()
    };

    for &n in &[32usize, 64, 128, 256, 512, 1024] {
        let input = gen_complex(n, n as u64 * 0x9e37_79b9);
        let fft = Fft::new(n);

        set_msa(Some(false));
        let mut expected = vec![Complex::default(); n];
        fft.fft(&input, &mut expected);

        set_msa(Some(true));
        let mut actual = vec![Complex::default(); n];
        fft.fft(&input, &mut actual);

        for (i, (&e, &a)) in expected.iter().zip(actual.iter()).enumerate() {
            if e.re.to_bits() != a.re.to_bits() || e.im.to_bits() != a.im.to_bits() {
                set_msa(if prev { None } else { Some(false) });
                return Err(format!("fft n={n} idx={i}: expected {e:?} ({:#x},{:#x}), got {a:?} ({:#x},{:#x})",
                    e.re.to_bits(), e.im.to_bits(), a.re.to_bits(), a.im.to_bits()));
            }
        }
        checked += n;
    }

    for &n in &[32usize, 64, 128, 256, 512, 1024, 2048] {
        let mut spec = Vec::with_capacity(n);
        let mut s = (n as u64 * 0x517c_c1b7) | 1;
        for _ in 0..n {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            spec.push(((s as i32) >> 16) as f32 * 0.001);
        }
        let mut mdct = Imdct::new_scaled(n, (2.0 / n as f64).sqrt());

        set_msa(Some(false));
        let mut expected = vec![0.0f32; 2 * n];
        mdct.imdct(&spec, &mut expected);

        set_msa(Some(true));
        let mut actual = vec![0.0f32; 2 * n];
        mdct.imdct(&spec, &mut actual);

        for (i, (&e, &a)) in expected.iter().zip(actual.iter()).enumerate() {
            if e.to_bits() != a.to_bits() {
                set_msa(if prev { None } else { Some(false) });
                return Err(format!("imdct n={n} idx={i}: expected {e} ({:#x}), got {a} ({:#x})",
                    e.to_bits(), a.to_bits()));
            }
        }
        checked += 2 * n;
    }

    set_msa(if prev { None } else { Some(false) });
    Ok(checked)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn q2msa_dsp_matches_scalar_bits() {
        #[cfg(all(target_arch = "mips", not(q2_dsp_no_msa)))]
        assert!(msa(), "expected HWCAP_MIPS_MSA on MIPS test target");
        let n = check_dsp().unwrap();
        assert!(n > 8000);
    }
}
