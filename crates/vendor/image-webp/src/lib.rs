//! Decoding and Encoding of WebP Images

#![deny(unsafe_code)]
#![deny(missing_docs)]
// [q2 patch] MIPS MSA intrinsics and target_feature are nightly-gated on MIPS builds only.
#![cfg_attr(target_arch = "mips", feature(stdarch_mips, mips_target_feature))]
// Increase recursion limit for the `quick_error!` macro.
#![recursion_limit = "256"]
// Enable nightly benchmark functionality if "_benchmarks" feature is enabled.
#![cfg_attr(all(test, feature = "_benchmarks"), feature(test))]
#[cfg(all(test, feature = "_benchmarks"))]
extern crate test;

pub use self::decoder::{
    DecodingError, LoopCount, UpsamplingMethod, WebPDecodeOptions, WebPDecoder,
};
pub use self::encoder::{ColorType, EncoderParams, EncodingError, WebPEncoder};

mod alpha_blending;
mod decoder;
mod encoder;
mod extended;
mod huffman;
mod loop_filter;
mod lossless;
mod lossless_transform;
// [q2 patch] MSA kernels for the Q2, their capability check and self-check.
#[allow(unsafe_code)]
mod q2msa;
mod transform;
mod vp8_arithmetic_decoder;
mod yuv;

pub mod vp8;

/// [q2 patch] Switches and the self-check of the Q2 copy (README.q2.md).
pub mod q2 {
    /// Whether VP8 decode kernels use MSA.
    pub fn msa() -> bool {
        crate::q2msa::msa()
    }

    /// `Some(false)` selects the scalar code, `Some(true)` MSA where the
    /// processor has it, `None` the default.
    pub fn set_msa(want: Option<bool>) {
        crate::q2msa::set_msa(want);
    }

    /// Compares every accelerated kernel against its scalar implementation across
    /// generated inputs.
    pub fn check(seed: u64, rounds: usize) -> Result<usize, String> {
        crate::q2msa::check(seed, rounds)
    }
}
