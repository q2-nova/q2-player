/* Stereo and mono f64 biquads. Local SIMD only; scalar callers retain their ABI.
 * No allocation, fused arithmetic, coefficient design or state across calls. */
#include <stddef.h>
#include <stdint.h>
#include <string.h>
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
static inline double silence_scalar(double x) {
    uint64_t u;
    memcpy(&u, &x, sizeof(u));
    u &= UINT64_C(0x7fffffffffffffff);
    double ax;
    memcpy(&ax, &u, sizeof(ax));
    return ax < 1e-24 ? 0.0 : x;
}
static inline double step_scalar(Filter *f, double x, size_t ch) {
    double y = f->b[0] * x + f->s[ch][0];
    f->s[ch][0] = silence_scalar((f->b[1] * x - f->a[0] * y) + f->s[ch][1]);
    f->s[ch][1] = silence_scalar(f->b[2] * x - f->a[1] * y);
    return y;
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
        if (n >= 2) {
            for (; k + 2 < count; k += 3) {
                Packed *pk0 = &packed[k];
                Packed *pk1 = &packed[k + 1];
                Packed *pk2 = &packed[k + 2];
                const v2f64 b00 = pk0->b0, b10 = pk0->b1, b20 = pk0->b2, a00 = pk0->a0, a10 = pk0->a1;
                v2f64 s00 = pk0->s0, s10 = pk0->s1;
                const v2f64 b01 = pk1->b0, b11 = pk1->b1, b21 = pk1->b2, a01 = pk1->a0, a11 = pk1->a1;
                v2f64 s01 = pk1->s0, s11 = pk1->s1;
                const v2f64 b02 = pk2->b0, b12 = pk2->b1, b22 = pk2->b2, a02 = pk2->a0, a12 = pk2->a1;
                v2f64 s02 = pk2->s0, s12 = pk2->s1;

                v2f64 x0 = buf[0];
                v2f64 y0 = b00 * x0 + s00;
                s00 = silence_with((b10 * x0 - a00 * y0) + s10, abs_mask, thresh);
                s10 = silence_with(b20 * x0 - a10 * y0, abs_mask, thresh);

                v2f64 x1 = buf[1];
                v2f64 y0_next = b00 * x1 + s00;
                v2f64 y1 = b01 * y0 + s01;
                s00 = silence_with((b10 * x1 - a00 * y0_next) + s10, abs_mask, thresh);
                s10 = silence_with(b20 * x1 - a10 * y0_next, abs_mask, thresh);
                s01 = silence_with((b11 * y0 - a01 * y1) + s11, abs_mask, thresh);
                s11 = silence_with(b21 * y0 - a11 * y1, abs_mask, thresh);
                y0 = y0_next;

                for (size_t i = 2; i < n; i++) {
                    v2f64 x_cur = buf[i];
                    y0_next = b00 * x_cur + s00;
                    v2f64 y1_next = b01 * y0 + s01;
                    v2f64 y2 = b02 * y1 + s02;
                    s00 = silence_with((b10 * x_cur - a00 * y0_next) + s10, abs_mask, thresh);
                    s10 = silence_with(b20 * x_cur - a10 * y0_next, abs_mask, thresh);
                    s01 = silence_with((b11 * y0 - a01 * y1_next) + s11, abs_mask, thresh);
                    s11 = silence_with(b21 * y0 - a11 * y1_next, abs_mask, thresh);
                    s02 = silence_with((b12 * y1 - a02 * y2) + s12, abs_mask, thresh);
                    s12 = silence_with(b22 * y1 - a12 * y2, abs_mask, thresh);
                    buf[i - 2] = y2;
                    y0 = y0_next;
                    y1 = y1_next;
                }

                v2f64 y1_next = b01 * y0 + s01;
                v2f64 y2 = b02 * y1 + s02;
                s01 = silence_with((b11 * y0 - a01 * y1_next) + s11, abs_mask, thresh);
                s11 = silence_with(b21 * y0 - a11 * y1_next, abs_mask, thresh);
                s02 = silence_with((b12 * y1 - a02 * y2) + s12, abs_mask, thresh);
                s12 = silence_with(b22 * y1 - a12 * y2, abs_mask, thresh);
                buf[n - 2] = y2;
                y1 = y1_next;

                y2 = b02 * y1 + s02;
                s02 = silence_with((b12 * y1 - a02 * y2) + s12, abs_mask, thresh);
                s12 = silence_with(b22 * y1 - a12 * y2, abs_mask, thresh);
                buf[n - 1] = y2;

                pk0->s0 = s00; pk0->s1 = s10;
                pk1->s0 = s01; pk1->s1 = s11;
                pk2->s0 = s02; pk2->s1 = s12;
            }
        }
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

void q2_eq_mono(Filter *f, size_t count, float *pcm, size_t frames, double gain) {
    /* Rust enforces the 20 headphone + 10 graphic maximum before entry. */
    if (!frames) return;
    Packed packed[15];
    size_t pairs = count / 2;
    for (size_t p = 0; p < pairs; p++) {
        Filter *q0 = &f[p * 2]; Filter *q1 = &f[p * 2 + 1]; Packed *pk = &packed[p];
        pk->b0 = (v2f64){q0->b[0], q1->b[0]}; pk->b1 = (v2f64){q0->b[1], q1->b[1]}; pk->b2 = (v2f64){q0->b[2], q1->b[2]};
        pk->a0 = (v2f64){q0->a[0], q1->a[0]}; pk->a1 = (v2f64){q0->a[1], q1->a[1]};
        pk->s0 = (v2f64){q0->s[0][0], q1->s[0][0]}; pk->s1 = (v2f64){q0->s[0][1], q1->s[0][1]};
    }
    Filter tail = count & 1 ? f[count - 1] : (Filter){0};
    const v2u64 abs_mask = {UINT64_C(0x7fffffffffffffff), UINT64_C(0x7fffffffffffffff)};
    const v2f64 thresh = splat(1e-24);
    double buf[Q2_EQ_BLOCK];
    for (size_t off = 0; off < frames; off += Q2_EQ_BLOCK) {
        size_t n = frames - off;
        if (n > Q2_EQ_BLOCK) n = Q2_EQ_BLOCK;
        float *pcm_p = pcm + off;
        for (size_t i = 0; i < n; i++) {
            buf[i] = (double)pcm_p[i] * gain;
        }
        size_t p = 0;
        if (n >= 3) {
            for (; p + 1 < pairs; p += 2) {
                Packed *pk0 = &packed[p];
                Packed *pk1 = &packed[p + 1];
                const v2f64 b00 = pk0->b0, b10 = pk0->b1, b20 = pk0->b2, a00 = pk0->a0, a10 = pk0->a1;
                v2f64 s00 = pk0->s0, s10 = pk0->s1;
                const v2f64 b01 = pk1->b0, b11 = pk1->b1, b21 = pk1->b2, a01 = pk1->a0, a11 = pk1->a1;
                v2f64 s01 = pk1->s0, s11 = pk1->s1;

                /* t = 0: advance filter 0 on buf[0]. */
                double x_init = buf[0];
                double u0 = b00[0] * x_init + s00[0];
                s00[0] = silence_scalar((b10[0] * x_init - a00[0] * u0) + s10[0]);
                s10[0] = silence_scalar(b20[0] * x_init - a10[0] * u0);

                /* t = 1: pk0 processes {buf[1], u0}. */
                v2f64 x1 = {buf[1], u0};
                v2f64 y1 = b00 * x1 + s00;
                s00 = silence_with((b10 * x1 - a00 * y1) + s10, abs_mask, thresh);
                s10 = silence_with(b20 * x1 - a10 * y1, abs_mask, thresh);
                u0 = y1[0];
                double v0 = y1[1];

                /* t = 2: pk0 processes {buf[2], u0}; feed v0 through filter 2 (pk1 lane 0). */
                v2f64 x2 = {buf[2], u0};
                v2f64 y2 = b00 * x2 + s00;
                s00 = silence_with((b10 * x2 - a00 * y2) + s10, abs_mask, thresh);
                s10 = silence_with(b20 * x2 - a10 * y2, abs_mask, thresh);
                double w0 = b01[0] * v0 + s01[0];
                s01[0] = silence_scalar((b11[0] * v0 - a01[0] * w0) + s11[0]);
                s11[0] = silence_scalar(b21[0] * v0 - a11[0] * w0);
                u0 = y2[0];
                v0 = y2[1];

                for (size_t i = 3; i < n; i++) {
                    v2f64 xa = {buf[i], u0};
                    v2f64 xb = {v0, w0};
                    v2f64 ya = b00 * xa + s00;
                    v2f64 yb = b01 * xb + s01;
                    s00 = silence_with((b10 * xa - a00 * ya) + s10, abs_mask, thresh);
                    s10 = silence_with(b20 * xa - a10 * ya, abs_mask, thresh);
                    s01 = silence_with((b11 * xb - a01 * yb) + s11, abs_mask, thresh);
                    s11 = silence_with(b21 * xb - a11 * yb, abs_mask, thresh);
                    buf[i - 3] = yb[1];
                    u0 = ya[0];
                    v0 = ya[1];
                    w0 = yb[0];
                }

                /* Epilogue n - 3, n - 2, n - 1 */
                double v_last = b00[1] * u0 + s00[1];
                s00[1] = silence_scalar((b10[1] * u0 - a00[1] * v_last) + s10[1]);
                s10[1] = silence_scalar(b20[1] * u0 - a10[1] * v_last);
                v2f64 xe1 = {v0, w0};
                v2f64 ye1 = b01 * xe1 + s01;
                s01 = silence_with((b11 * xe1 - a01 * ye1) + s11, abs_mask, thresh);
                s11 = silence_with(b21 * xe1 - a11 * ye1, abs_mask, thresh);
                buf[n - 3] = ye1[1];
                w0 = ye1[0];

                v2f64 xe2 = {v_last, w0};
                v2f64 ye2 = b01 * xe2 + s01;
                s01 = silence_with((b11 * xe2 - a01 * ye2) + s11, abs_mask, thresh);
                s11 = silence_with(b21 * xe2 - a11 * ye2, abs_mask, thresh);
                buf[n - 2] = ye2[1];
                w0 = ye2[0];

                double y_last = b01[1] * w0 + s01[1];
                s01[1] = silence_scalar((b11[1] * w0 - a01[1] * y_last) + s11[1]);
                s11[1] = silence_scalar(b21[1] * w0 - a11[1] * y_last);
                buf[n - 1] = y_last;

                pk0->s0 = s00; pk0->s1 = s10;
                pk1->s0 = s01; pk1->s1 = s11;
            }
        }
        for (; p < pairs; p++) {
            Packed *pk = &packed[p];
            const v2f64 b0 = pk->b0, b1 = pk->b1, b2 = pk->b2, a0 = pk->a0, a1 = pk->a1;
            v2f64 s0 = pk->s0, s1 = pk->s1;
            double x0 = buf[0];
            double u0 = b0[0] * x0 + s0[0];
            s0[0] = silence_scalar((b1[0] * x0 - a0[0] * u0) + s1[0]);
            s1[0] = silence_scalar(b2[0] * x0 - a1[0] * u0);
            for (size_t i = 1; i < n; i++) {
                v2f64 x = {buf[i], u0};
                v2f64 y = b0 * x + s0;
                s0 = silence_with((b1 * x - a0 * y) + s1, abs_mask, thresh);
                s1 = silence_with(b2 * x - a1 * y, abs_mask, thresh);
                buf[i - 1] = y[1];
                u0 = y[0];
            }
            double y_last = b0[1] * u0 + s0[1];
            s0[1] = silence_scalar((b1[1] * u0 - a0[1] * y_last) + s1[1]);
            s1[1] = silence_scalar(b2[1] * u0 - a1[1] * y_last);
            buf[n - 1] = y_last;
            pk->s0 = s0; pk->s1 = s1;
        }
        if (count & 1) {
            for (size_t i = 0; i < n; i++) {
                buf[i] = step_scalar(&tail, buf[i], 0);
            }
        }
        for (size_t i = 0; i < n; i++) {
            pcm_p[i] = (float)buf[i];
        }
    }
    for (size_t p = 0; p < pairs; p++) {
        Packed *pk = &packed[p];
        Filter *q0 = &f[p * 2]; Filter *q1 = &f[p * 2 + 1];
        q0->s[0][0] = pk->s0[0]; q0->s[0][1] = pk->s1[0];
        q1->s[0][0] = pk->s0[1]; q1->s[0][1] = pk->s1[1];
    }
    if (count & 1) {
        f[count - 1].s[0][0] = tail.s[0][0];
        f[count - 1].s[0][1] = tail.s[0][1];
    }
}
