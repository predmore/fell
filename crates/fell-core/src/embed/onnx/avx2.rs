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
    use tract_onnx::prelude::{IntoRunnable, SpecialOps, Tensor, TypedFact, TypedModel, tvec};
    use tract_onnx::tract_core::ops::matmul::ModePicker;
    use tract_onnx::tract_core::ops::matmul::optimized::{
        AddMatMulGeometry, MapOutputAxisToInput, MatMulOperand, OptMatMul, ProtoFusedSpec,
    };

    use tract_linalg::MmmDispatch;
    use tract_linalg::mmm::{OutputStoreSpec, Query};
    use tract_linalg::x86_64::mmm::avx2_mmm_i32_8x8;

    #[test]
    fn int8_dispatch_prefers_vex_without_vnni() {
        let avx2 = IsaSet::of_arch(Arch::X86_64)
            .with(Isa::X86_64Avx)
            .with(Isa::X86_64Avx2)
            .with(Isa::X86_64Fma);
        let avx512f = avx2.with(Isa::X86_64Avx512f);
        // A width below 16 pins the 8x8 AVX-512 VNNI kernel even on hosts
        // where tract would otherwise prefer its wider 16x16 sibling.
        let query = Query::plain(DatumType::I32, Some(384), Some(384), Some(8));

        for isa in [avx2, avx512f] {
            let dispatch = MmmDispatch::for_isa(isa);
            let tiers = dispatch.tiers();
            assert_eq!(tiers[0].name, "fell-avx2-int8");
            assert!(tiers.iter().any(|tier| tier.name == "avx2"));
            let (kernel, _, _) = dispatch.pick(&query).unwrap();
            assert_eq!(kernel.name(), "avx_mmm_i32_8x4_fell");
        }

        for (isa, tier, vnni_kernel) in [
            (
                avx512f.with(Isa::X86_64Avx512Vnni),
                "avx512vnni",
                "avx512vnni_mmm_i32_8x8",
            ),
            (
                avx512f.with(Isa::X86_64AvxVnni),
                "avxvnni",
                "avxvnni_mmm_i32_8x8",
            ),
            (
                avx2.with(Isa::X86_64AvxVnni),
                "avxvnni",
                "avxvnni_mmm_i32_8x8",
            ),
        ] {
            let dispatch = MmmDispatch::for_isa(isa);
            let tiers = dispatch.tiers();
            assert!(!tiers.iter().any(|tier| tier.name == "fell-avx2-int8"));
            // Tract omits each VNNI tier if the assembler lacks support.
            let expected = if tiers.iter().any(|registered| registered.name == tier) {
                vnni_kernel
            } else {
                "avx2_mmm_i32_8x8"
            };
            let (kernel, _, _) = dispatch.pick(&query).unwrap();
            assert_eq!(kernel.name(), expected, "{isa:?}");
        }
    }

    #[test]
    fn vex_int8_matches_stock_avx2() {
        let vex = fallback_kernel();
        let stock = avx2_mmm_i32_8x8.mmm();
        if !vex.runnable() || !stock.runnable() {
            return;
        }

        // Exercise full and partial tiles with signed input at both extremes.
        let (m, k, n) = (9, 8, 9);
        let values = [i8::MIN, i8::MAX, -1, 0, 1];
        let a: Vec<_> = values.iter().copied().cycle().take(m * k).collect();
        let b: Vec<_> = values.iter().rev().copied().cycle().take(k * n).collect();
        let a = Tensor::from_shape(&[m, k], &a).unwrap();
        let b = Tensor::from_shape(&[k, n], &b).unwrap();

        let multiply = |kernel: Box<dyn MatMatMul>| {
            // Both kernels use packing 1 for i8 operands with i32 output.
            let packing = 1;
            let (pack_a, pack_b) = &kernel.packings()[packing];
            let multiply = ProtoFusedSpec::AddMatMul {
                geo: AddMatMulGeometry {
                    k: k.into(),
                    c_to_a_axis_mapping: MapOutputAxisToInput(tvec!()),
                    c_to_b_axis_mapping: MapOutputAxisToInput(tvec!()),
                },
                a: MatMulOperand::Const(pack_a.prepare_one(&a, 1, 0).unwrap()),
                b: MatMulOperand::Const(pack_b.prepare_one(&b, 0, 1).unwrap()),
                packings: vec![(packing, None)],
            };
            let store = ProtoFusedSpec::Store(vec![OutputStoreSpec::View {
                m_axis: Some(0),
                n_axis: Some(1),
                mr: kernel.mr(),
                nr: kernel.nr(),
            }]);
            let matmul = OptMatMul::new(
                vec![kernel],
                ModePicker::Single,
                TypedFact::dt_shape(DatumType::I32, [m, n]),
                Some(0),
                Some(1),
                vec![multiply, store],
                true,
            )
            .unwrap();
            let mut model = TypedModel::default();
            let outputs = model.wire_node("matmul", matmul, &[]).unwrap();
            model.select_output_outlets(&outputs).unwrap();
            model.into_runnable().unwrap().run(tvec!()).unwrap()
        };

        assert_eq!(multiply(vex), multiply(stock));
    }
}
