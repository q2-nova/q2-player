// Symphonia
// Copyright (c) 2019-2022 The Project Symphonia Developers.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// [q2 patch] MSA kernels in dsp/q2msa.rs use core::arch::mips intrinsics inside
// #[target_feature] functions (nightly features on the Q2 build).
#![cfg_attr(not(target_arch = "mips"), forbid(unsafe_code))]
#![cfg_attr(target_arch = "mips", feature(stdarch_mips, mips_target_feature))]
// The following lints are allowed in all Symphonia crates. Please see clippy.toml for their
// justification.
#![allow(clippy::comparison_chain)]
#![allow(clippy::excessive_precision)]
#![allow(clippy::identity_op)]
#![allow(clippy::manual_range_contains)]

pub mod audio;
pub mod checksum;
pub mod codecs;
pub mod conv;
pub mod dsp;
pub mod errors;
pub mod formats;
pub mod io;
pub mod meta;
pub mod probe;
pub mod sample;
pub mod units;
pub mod util;

/// [q2 patch] Switches and the self-check of the Q2 copy (README.q2.md).
pub mod q2 {
    /// Whether FFT and IMDCT use MSA.
    pub fn msa() -> bool {
        crate::dsp::q2msa::msa()
    }

    /// `Some(false)` selects scalar DSP, `Some(true)` MSA where the processor
    /// has it, `None` the default.
    pub fn set_msa(want: Option<bool>) {
        crate::dsp::q2msa::set_msa(want);
    }

    /// Compares MSA FFT and IMDCT with the scalar code bit-for-bit.
    pub fn check_dsp() -> Result<usize, String> {
        crate::dsp::q2msa::check_dsp()
    }
}
