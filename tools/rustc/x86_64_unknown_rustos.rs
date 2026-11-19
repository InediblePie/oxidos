use crate::spec::{
    Arch, Cc, LinkerFlavor, Lld, Os, PanicStrategy, RelocModel, RelroLevel, StackProbeType, Target, TargetMetadata,
    TargetOptions,
};

// Must describe exactly the same target as std-port/x86_64-unknown-rustos.json (the target the
// sysroot's std is built for on the host): `cargo xtask rustc-test` compares
// `--print target-spec-json` of both. `rust-lld` is our `rld` on rustos (a symlink in the
// sysroot's tools directory, `lib/rustlib/x86_64-unknown-rustos/bin`).
pub(crate) fn target() -> Target {
    Target {
        llvm_target: "x86_64-unknown-none-elf".into(),
        metadata: TargetMetadata {
            description: Some("rust_os (hobby OS)".into()),
            tier: Some(3),
            host_tools: Some(true),
            std: Some(true),
        },
        pointer_width: 64,
        arch: Arch::X86_64,
        data_layout:
            "e-m:e-p270:32:32-p271:32:32-p272:64:64-i64:64-i128:128-f80:128-n8:16:32:64-S128".into(),
        options: TargetOptions {
            os: Os::Rustos,
            cpu: "x86-64".into(),
            features: "-mmx,+sse,+sse2,-sse3,-ssse3,-sse4.1,-sse4.2,-avx,-avx2".into(),
            linker: Some("rust-lld".into()),
            linker_flavor: LinkerFlavor::Gnu(Cc::No, Lld::Yes),
            dynamic_linking: true,
            dll_prefix: "lib".into(),
            dll_suffix: ".so".into(),
            executables: true,
            has_thread_local: true,
            panic_strategy: PanicStrategy::Unwind,
            plt_by_default: false,
            position_independent_executables: true,
            relocation_model: RelocModel::Pic,
            // Nothing applies PT_GNU_RELRO yet (docs/BACKLOG.md).
            relro_level: RelroLevel::Off,
            max_atomic_width: Some(64),
            stack_probes: StackProbeType::Inline,
            ..Default::default()
        },
    }
}
