//! Work around tract 0.23.10's AVX2 int8 GEMM. Its legacy SSE `movq` in
//! the inner loop and `extractps` in the store mix with 256-bit AVX
//! instructions. Use tract's VEX-encoded integer kernel on AVX2 CPUs without
//! VNNI, including those with AVX-512F alone.

use tract_onnx::prelude::{DatumType, tract_linalg};

use tract_linalg::isa::{self, Arch, Isa, IsaSet};
use tract_linalg::mmm::MatMatMul;
use tract_linalg::mmm_routines::MmmRoutine;
use tract_linalg::mmm_tiers::MmmTier;
use tract_linalg::x86_64::mmm::avx_mmm_i32_8x4;

const KERNEL: &str = "avx_mmm_i32_8x4_fell";

fn needs_fallback(isa: &IsaSet) -> bool {
    isa.has(Isa::X86_64Avx2) && !isa.has(Isa::X86_64Avx512Vnni) && !isa.has(Isa::X86_64AvxVnni)
}

fn fallback_kernel() -> Box<dyn MatMatMul> {
    let mut kernel = avx_mmm_i32_8x4.clone().with_boost(|| {
        if needs_fallback(&isa::native()) {
            // Tract ranks kernels by ISA when the sequence length is
            // symbolic. Prefer the fallback over the stock AVX2 kernel.
            isa::peer_of(Isa::X86_64Avx, Isa::X86_64Avx2) + 1
        } else {
            isa::NEVER_PREFERRED
        }
    });
    kernel.name = KERNEL.into();
    kernel.mmm()
}

inventory::submit! { MmmRoutine { make: fallback_kernel } }

// Tract consults the tier before ranking kernels when the output width is known.
inventory::submit! {
    MmmTier {
        arch: Some(Arch::X86_64),
        precedence: 9,
        name: "fell-avx2-int8",
        applies: needs_fallback,
        preferred: |_, dt, query, _| (dt == DatumType::I32 && query.n != Some(1)).then_some(KERNEL),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tract_linalg::MmmDispatch;
    use tract_linalg::mmm::Query;

    #[test]
    fn int8_dispatch_prefers_vex_without_vnni() {
        let avx2 = IsaSet::of_arch(Arch::X86_64)
            .with(Isa::X86_64Avx)
            .with(Isa::X86_64Avx2)
            .with(Isa::X86_64Fma);
        let avx512f = avx2.with(Isa::X86_64Avx512f);
        let query = Query::plain(DatumType::I32, Some(384), Some(384), Some(32));

        for isa in [avx2, avx512f] {
            let dispatch = MmmDispatch::for_isa(isa);
            let tiers = dispatch.tiers();
            assert_eq!(tiers[0].name, "fell-avx2-int8");
            assert!(tiers.iter().any(|tier| tier.name == "avx2"));
            let (kernel, _, _) = dispatch.pick(&query).unwrap();
            assert_eq!(kernel.name(), "avx_mmm_i32_8x4_fell");
        }

        assert!(!needs_fallback(&avx2.with(Isa::X86_64AvxVnni)));
        assert!(!needs_fallback(&avx512f.with(Isa::X86_64Avx512Vnni)));
    }
}
