/* Stereo f64 biquads. Local SIMD only; scalar callers retain their ABI.
 * No allocation, fused arithmetic, coefficient design or state across calls. */
#include <stddef.h>
#include <stdint.h>
#if defined(__mips_msa)
#include <msa.h>
#else
/* Native tests exercise the same packet/FFI layout and equations. */
typedef double v2f64 __attribute__((vector_size(16)));
typedef uint64_t v2u64 __attribute__((vector_size(16)));
#endif
typedef struct { double b[3], a[2], s[2][2]; } Filter;
typedef struct { v2f64 b0,b1,b2,a0,a1,s0,s1; } Packed;
enum { Q2_EQ_BLOCK = 64 };
static inline v2f64 splat(double x) { return (v2f64){x,x}; }
static inline v2f64 silence_with(v2f64 x, v2u64 abs_mask, v2f64 thresh) {
    v2u64 absolute = (v2u64)x & abs_mask;
    return (v2f64)((v2u64)x & ~(v2u64)((v2f64)absolute < thresh));
}
void q2_eq_stereo(Filter *f, size_t count, float *pcm, size_t frames, double gain) {
    /* Rust enforces the 20 headphone + 10 graphic maximum before entry. */
    if (!frames) return;
    Packed packed[30];
    for (size_t k = 0; k < count; k++) {
        Filter *q = &f[k]; Packed *p = &packed[k];
        p->b0 = splat(q->b[0]); p->b1 = splat(q->b[1]); p->b2 = splat(q->b[2]);
        p->a0 = splat(q->a[0]); p->a1 = splat(q->a[1]);
        p->s0 = (v2f64){q->s[0][0], q->s[1][0]}; p->s1 = (v2f64){q->s[0][1], q->s[1][1]};
    }
    const v2f64 vgain = splat(gain);
    const v2u64 abs_mask = {UINT64_C(0x7fffffffffffffff), UINT64_C(0x7fffffffffffffff)};
    const v2f64 thresh = splat(1e-24);
    v2f64 buf[Q2_EQ_BLOCK];
    /* Process in 64-frame L1D-resident blocks so each filter's coefficients and
     * state stay in vector registers across the block instead of spilling in the
     * per-frame cascade loop. */
    for (size_t off = 0; off < frames; off += Q2_EQ_BLOCK) {
        size_t n = frames - off;
        if (n > Q2_EQ_BLOCK) n = Q2_EQ_BLOCK;
        float *p = pcm + off * 2;
        for (size_t i = 0; i < n; i++) {
            v2f64 x = {(double)p[i * 2], (double)p[i * 2 + 1]};
            buf[i] = x * vgain;
        }
        size_t k = 0;
        for (; k + 1 < count; k += 2) {
            Packed *pk0 = &packed[k];
            Packed *pk1 = &packed[k + 1];
            const v2f64 b00 = pk0->b0, b10 = pk0->b1, b20 = pk0->b2, a00 = pk0->a0, a10 = pk0->a1;
            v2f64 s00 = pk0->s0, s10 = pk0->s1;
            const v2f64 b01 = pk1->b0, b11 = pk1->b1, b21 = pk1->b2, a01 = pk1->a0, a11 = pk1->a1;
            v2f64 s01 = pk1->s0, s11 = pk1->s1;
            v2f64 x0 = buf[0];
            v2f64 y0 = b00 * x0 + s00;
            s00 = silence_with((b10 * x0 - a00 * y0) + s10, abs_mask, thresh);
            s10 = silence_with(b20 * x0 - a10 * y0, abs_mask, thresh);
            for (size_t i = 1; i < n; i++) {
                v2f64 x_next = buf[i];
                v2f64 y0_next = b00 * x_next + s00;
                v2f64 y1 = b01 * y0 + s01;
                s00 = silence_with((b10 * x_next - a00 * y0_next) + s10, abs_mask, thresh);
                s10 = silence_with(b20 * x_next - a10 * y0_next, abs_mask, thresh);
                s01 = silence_with((b11 * y0 - a01 * y1) + s11, abs_mask, thresh);
                s11 = silence_with(b21 * y0 - a11 * y1, abs_mask, thresh);
                buf[i - 1] = y1;
                y0 = y0_next;
            }
            v2f64 y1 = b01 * y0 + s01;
            s01 = silence_with((b11 * y0 - a01 * y1) + s11, abs_mask, thresh);
            s11 = silence_with(b21 * y0 - a11 * y1, abs_mask, thresh);
            buf[n - 1] = y1;
            pk0->s0 = s00; pk0->s1 = s10;
            pk1->s0 = s01; pk1->s1 = s11;
        }
        if (k < count) {
            Packed *pk = &packed[k];
            const v2f64 b0 = pk->b0, b1 = pk->b1, b2 = pk->b2, a0 = pk->a0, a1 = pk->a1;
            v2f64 s0 = pk->s0, s1 = pk->s1;
            for (size_t i = 0; i < n; i++) {
                v2f64 x = buf[i];
                v2f64 y = b0 * x + s0;
                s0 = silence_with((b1 * x - a0 * y) + s1, abs_mask, thresh);
                s1 = silence_with(b2 * x - a1 * y, abs_mask, thresh);
                buf[i] = y;
            }
            pk->s0 = s0; pk->s1 = s1;
        }
        for (size_t i = 0; i < n; i++) {
            v2f64 x = buf[i];
            p[i * 2] = (float)x[0];
            p[i * 2 + 1] = (float)x[1];
        }
    }
    for (size_t k = 0; k < count; k++) {
        Packed *p = &packed[k]; Filter *q = &f[k];
        q->s[0][0] = p->s0[0]; q->s[1][0] = p->s0[1];
        q->s[0][1] = p->s1[0]; q->s[1][1] = p->s1[1];
    }
}
