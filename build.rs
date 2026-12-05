use std::env;
use std::path::PathBuf;

fn defined(var: &str) -> bool {
    println!("cargo::rerun-if-env-changed={}", var);
    env::var_os(var).is_some()
}

fn is_ci() -> bool {
    defined("BLAKE3_CI")
}

fn warn(warning: &str) {
    assert!(!warning.contains("\n"));
    println!("cargo::warning={}", warning);
    if is_ci() {
        println!("cargo::warning=Warnings in CI are treated as errors. Build failed.");
        std::process::exit(1);
    }
}

fn is_x86_64() -> bool {
    env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("x86_64")
}

fn is_aarch64() -> bool {
    env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("aarch64")
}

fn new_build() -> cc::Build {
    let mut build = cc::Build::new();
    build.flag("-std=c11");
    // Do NOT trigger a rebuild any time the env changes (e.g. $PATH).
    // This prevents all downstream crates from being rebuilt when `cargo check`
    // or `cargo build` are run in different environments, like Rust Analyzer
    // vs. in the terminal vs. in a Git pre-commit hook.
    build.emit_rerun_if_env_changed(false);
    build
}

/// The x86-64 kernels' assembler: a C compiler that takes the AVX-512
/// flags, as GCC 12 and Clang do. Without one the build stops, as on
/// AArch64, pointing to official BLAKE3: this crate runs its assembly or
/// nothing.
fn assert_assembles_x86() {
    let build = new_build();
    let compiler = build.get_compiler().path().to_owned();
    // Both flags we use. If -mavx512f works, then -mavx512vl will probably
    // always work too, but we might as well be thorough.
    let takes = |flag| build.is_flag_supported(flag).unwrap_or(false);
    assert!(
        takes("-mavx512f") && takes("-mavx512vl"),
        "blake3-servil: {compiler:?} is not a C compiler that assembles the x86-64 kernels \
         (GCC 12 or later, or Clang); use official BLAKE3 for a build without assembly (https://github.com/BLAKE3-team/BLAKE3)"
    );
}

fn build_sse41_avx2_assembly() {
    // Build the assembly implementations for SSE4.1 and AVX2.
    assert!(is_x86_64());
    println!("cargo::rustc-cfg=blake3_sse41_ffi");
    println!("cargo::rustc-cfg=blake3_avx2_ffi");
    let mut build = new_build();
    // The Unix assembly (Linux and macOS: the files carry macOS's one
    // difference themselves).
    build.file("c/blake3_sse41_x86-64_unix.S");
    build.file("c/blake3_avx2_x86-64_unix.S");
    // BLAKE3-Servil's own kernels (the pass with a partial chunk, the chunk root
    // in one call).
    build.file("c/blake3_partial_x86-64_unix.S");
    build.file("c/blake3_chunk_root_x86-64_unix.S");
    build.compile("blake3_sse41_avx2_assembly");
}

fn build_avx512_assembly() {
    // Build the assembly implementation for AVX-512.
    assert!(is_x86_64());
    println!("cargo::rustc-cfg=blake3_avx512_ffi");
    let mut build = new_build();
    build.file("c/blake3_avx512_x86-64_unix.S");
    // The wide kernels (32 inputs a pass; tools/gen_avx512_32.py): ELF
    // directives, so Linux, the one x86-64 target.
    if env::var("CARGO_CFG_TARGET_OS").unwrap() == "linux" {
        build.file("c/blake3_avx512_32.S");
        if env::var_os("CARGO_FEATURE_STD").is_some() {
            build.file("c/blake3_output16.S");
            build.file("c/blake3_output8.S");
        }
    }
    // Older versions of Clang require these flags, even for assembly. See
    // https://github.com/BLAKE3-team/BLAKE3/issues/79.
    build.flag("-mavx512f");
    build.flag("-mavx512vl");
    build.compile("blake3_avx512_assembly");
}

// Whether this build assembles `source` with `flag`, as it will assemble the
// kernel files: with the caller's CFLAGS, and with the `.arch` directive that
// opens each kernel file, which reaches the assembler whatever -march the
// flags end with. A test of the flag alone passes under CFLAGS=-march=native,
// whose -march overrides the flag, while an assembler that predates the
// extension still rejects the kernel file's `.arch` line.
fn assembles(name: &str, flag: &str, source: &str) -> bool {
    let path = PathBuf::from(env::var("OUT_DIR").unwrap()).join(format!("probe_{name}.S"));
    std::fs::write(&path, source).unwrap();
    let mut build = new_build();
    build.file(&path).flag(flag).cargo_metadata(false).cargo_warnings(false);
    build.try_compile(&format!("probe_{name}")).is_ok()
}

// The SME2 assembly implementation needs an assembler that understands
// `.arch armv9-a+sme2` (Clang/LLVM 17+, Xcode 15+, or binutils 2.41+ with
// GCC 14+). With an older compiler the crate builds without the SME2 kernel,
// with a warning: only CPUs with SME2 (Apple M4 and later) run it, and the
// NEON and scalar kernels serve every AArch64 CPU. Common Linux systems
// (Debian 12, Raspberry Pi OS) ship such compilers.
fn c_compiler_supports_sme2() -> bool {
    let compiler = new_build().get_compiler().path().to_owned();
    let supported = assembles(
        "sme2",
        "-march=armv9-a+sme2",
        ".arch armv9-a+sme2\nrdsvl x0, #1\nmrs x16, tpidr2_el0\nstr za[w12, 0], [x14]\naddsvl x14, x14, #1\nsmstart sm\nsmstop sm\n",
    );
    if !supported {
        warn(&format!(
            "blake3-servil: {compiler:?} cannot assemble SME2 (-march=armv9-a+sme2), so this \
             build leaves out the SME2 kernel, which Apple M4 and later CPUs run. Clang/LLVM 17 \
             or later (for example CC=clang-19), Xcode 15 or later, or GCC 14 or later builds it."
        ));
    }
    supported
}

fn build_sme2_assembly() {
    // The SME2 implementation is assembly only. It requires runtime
    // detection (see platform.rs), and it requires a 512-bit streaming vector
    // length, which the kernel checks for itself.
    assert!(is_aarch64());
    println!("cargo::rustc-cfg=blake3_sme2");
    println!("cargo::metadata=sme2=1");
    let mut build = new_build();
    build.file("c/blake3_sme2_aarch64.S");
    // Generated by tools/gen_sme2_hybrid.py: SME2 groups with an integer lane.
    build.file("c/blake3_sme2_hybrid_aarch64.S");
    build.flag("-march=armv9-a+sme2");
    build.compile("blake3_sme2_assembly");
}

// The integer + NEON kernels need an assembler that knows armv8.2-a+sha3
// (GNU as 2.30+, LLVM 7+). With an older one the build stops and says so.
fn assert_assembles_sha3() {
    let compiler = new_build().get_compiler().path().to_owned();
    assert!(
        assembles("sha3", "-march=armv8.2-a+sha3", ".arch armv8.2-a+sha3\nxar v0.2d, v1.2d, v2.2d, #1\n"),
        "blake3-servil: {compiler:?} cannot assemble armv8.2-a+sha3, which the AArch64 kernels need \
         (GNU as 2.30 or later, or Clang/LLVM 7 or later); use official BLAKE3 for a build without assembly (https://github.com/BLAKE3-team/BLAKE3)"
    );
}

fn build_neon_hybrid_assembly() {
    // Integer + NEON kernels for one to fifteen chunks (and parents). The
    // pair kernels use `xar` from the SHA-3 extension, detected at runtime;
    // the scalar and quad kernels run everywhere. Assembling needs an
    // assembler that knows armv8.2-a+sha3 (GNU as 2.30+, LLVM 7+).
    assert!(is_aarch64());
    let mut build = new_build();
    build.file("c/blake3_neon_hybrid_aarch64.S");
    build.compile("blake3_neon_hybrid_assembly");
}

const ODE_CONTRACT_X86_64: &str = "b4tzpf3xxihg6uq7clcqohn5dquahxqem2amqnk7eztgctqhzwhq";
const ODE_CONTRACT_AARCH64: &str = "fzjuj7wd3iustrohzpgns3kox3pd5mz2za3qgqnr5mg5wteko6ea";
const ODE_CONTRACT_CV_FINALIZE: &str = "2fvrynj4gxf4usc5ev6cfcaivy4veo6lchlhbweizp7vnuqsjrga";
const ODE_CONTRACT_XOF: &str = "2v2aqim2fioddfbyx53eutgpnbk3463zm4i5nzzjxj3tqlmgv32a";
const ODE_CONTRACT_CT_EQ: &str = "rpxfmeixumkaoep4wemhcysirkt7uciujxzihzc4m6obijc7bvmq";

fn audit_ode_bundle(
    src_obj_path: &str,
    src_proof_path: &str,
    audit_obj_path: &std::path::Path,
    audit_proof_path: &std::path::Path,
    expect_contract: &str,
) {
    println!("cargo::rerun-if-changed={src_obj_path}");
    println!("cargo::rerun-if-changed={src_proof_path}");
    for var in [
        "ODE_AUDIT_CMD",
        "ODE_REPO",
        "ODE_PYTHON",
        "ODE_VERIFIER",
        "ODE_REQUIRE_AUDIT",
        "ODE_SKIP_AUDIT",
    ] {
        println!("cargo::rerun-if-env-changed={var}");
    }
    if env::var("ODE_SKIP_AUDIT").ok().as_deref() == Some("1") {
        warn(&format!("ode-verified: ODE_SKIP_AUDIT=1 set; skipping ode audit of {src_obj_path}"));
        return;
    }

    let mut auto_verifier: Option<&'static str> = None;
    let mut cmd = if let Ok(explicit) = env::var("ODE_AUDIT_CMD") {
        std::process::Command::new(explicit)
    } else if let Ok(repo) = env::var("ODE_REPO") {
        let repo_path = PathBuf::from(&repo);
        let tool = repo_path.join("lang").join("ode_tool.py");
        let lean_bin = repo_path
            .join("proof-core")
            .join(".lake")
            .join("build")
            .join("bin")
            .join("odeverify");
        auto_verifier = Some(if lean_bin.is_file() { "both" } else { "verify2" });
        let py = env::var("ODE_PYTHON").unwrap_or_else(|_| "python3".to_string());
        let mut c = std::process::Command::new(py);
        c.arg(tool);
        c
    } else if std::process::Command::new("ode").arg("--help").output().is_ok() {
        std::process::Command::new("ode")
    } else {
        if env::var("ODE_REQUIRE_AUDIT").ok().as_deref() == Some("1") {
            panic!(
                "ode-verified: ODE_REQUIRE_AUDIT=1 is set, but no `ode` auditor was found \
                 (set ODE_REPO=/path/to/ode or ODE_AUDIT_CMD=/path/to/ode)"
            );
        }
        warn(&format!(
            "ode-verified: `ode` auditor not found; set ODE_REPO=/path/to/ode (and \
             ODE_REQUIRE_AUDIT=1 to fail if absent) to run `ode audit` automatically during build"
        ));
        return;
    };

    cmd.arg("audit")
        .arg(audit_obj_path)
        .arg("--proof")
        .arg(audit_proof_path)
        .args(["--expect-contract", expect_contract]);
    let verifier = env::var("ODE_VERIFIER")
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(|| auto_verifier.map(String::from));
    if let Some(v) = verifier {
        cmd.args(["--verifier", &v]);
    }
    let output = cmd.output().unwrap_or_else(|e| {
        panic!("ode-verified: failed to run `ode audit` on {src_obj_path}: {e}");
    });
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() || !stdout.contains("VERDICT:           shown") {
        panic!(
            "ode-verified: `ode audit` REFUSED {src_obj_path} against contract {expect_contract}!\n\
             exit: {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
            output.status.code()
        );
    }
}

fn rd_u16(b: &[u8], off: usize) -> u16 {
    let end = off.checked_add(2).expect("u16 offset overflow");
    u16::from_le_bytes(b[off..end].try_into().unwrap())
}
fn rd_u32(b: &[u8], off: usize) -> u32 {
    let end = off.checked_add(4).expect("u32 offset overflow");
    u32::from_le_bytes(b[off..end].try_into().unwrap())
}
fn rd_u64(b: &[u8], off: usize) -> u64 {
    let end = off.checked_add(8).expect("u64 offset overflow");
    u64::from_le_bytes(b[off..end].try_into().unwrap())
}
fn rd_i64(b: &[u8], off: usize) -> i64 {
    let end = off.checked_add(8).expect("i64 offset overflow");
    i64::from_le_bytes(b[off..end].try_into().unwrap())
}
fn cstr_at(tbl: &[u8], off: usize) -> &str {
    assert!(off < tbl.len(), "elf string offset out of bounds");
    let end = tbl[off..]
        .iter()
        .position(|&c| c == 0)
        .expect("elf string missing NUL terminator");
    std::str::from_utf8(&tbl[off..off + end]).expect("valid utf-8 elf string")
}

/// Snapshot and audit `obj_path` + `proof_path` against `expect_contract`, then
/// parse the exact audited ELF64 bytes directly and emit a portable `.S` file
/// in `OUT_DIR` (with zero separate hand-maintained `.S` byte dumps).
fn build_verified_ode_asm(
    obj_path: &str,
    proof_path: &str,
    expect_contract: &str,
    c_symbol: &str,
    is_x86: bool,
) -> PathBuf {
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let data = std::fs::read(obj_path)
        .unwrap_or_else(|e| panic!("ode-verified: failed to read {obj_path}: {e}"));
    let proof_bytes = std::fs::read(proof_path)
        .unwrap_or_else(|e| panic!("ode-verified: failed to read {proof_path}: {e}"));

    // Snapshot exact bytes into OUT_DIR before auditing so `ode audit` and the
    // ELF parser below operate on identical bytes (closing pathname TOCTOU).
    let snap_obj = out_dir.join(format!("{c_symbol}.audit.o"));
    let snap_proof = out_dir.join(format!("{c_symbol}.audit.proof"));
    std::fs::write(&snap_obj, &data)
        .unwrap_or_else(|e| panic!("ode-verified: failed to write {snap_obj:?}: {e}"));
    std::fs::write(&snap_proof, &proof_bytes)
        .unwrap_or_else(|e| panic!("ode-verified: failed to write {snap_proof:?}: {e}"));
    audit_ode_bundle(obj_path, proof_path, &snap_obj, &snap_proof, expect_contract);
    assert_eq!(
        std::fs::read(&snap_obj).expect("re-read audited snapshot"),
        data,
        "{obj_path}: audited snapshot changed on disk during build"
    );

    assert!(data.len() >= 64 && &data[0..4] == b"\x7fELF", "{obj_path}: not ELF");
    assert_eq!(data[4], 2, "{obj_path}: not ELF64");
    assert_eq!(data[5], 1, "{obj_path}: not little-endian");
    assert_eq!(rd_u16(&data, 16), 1, "{obj_path}: not ET_REL");
    let want_mach: u16 = if is_x86 { 62 } else { 183 };
    assert_eq!(rd_u16(&data, 18), want_mach, "{obj_path}: unexpected e_machine");

    let shoff = usize::try_from(rd_u64(&data, 40)).expect("shoff usize overflow");
    let shentsize = usize::from(rd_u16(&data, 58));
    let shnum = usize::from(rd_u16(&data, 60));
    let shstrndx = usize::from(rd_u16(&data, 62));
    assert_eq!(shentsize, 64, "{obj_path}: unexpected shentsize");
    let sh_end = shoff
        .checked_add(shnum.checked_mul(64).expect("shnum overflow"))
        .expect("shoff end overflow");
    assert!(sh_end <= data.len() && shstrndx < shnum, "{obj_path}: invalid section table");

    let sec_hdr = |idx: usize| -> usize { shoff + idx * 64 };
    let sec_slice = |idx: usize| -> &[u8] {
        let h = sec_hdr(idx);
        let off = usize::try_from(rd_u64(&data, h + 24)).expect("sh_offset overflow");
        let sz = usize::try_from(rd_u64(&data, h + 32)).expect("sh_size overflow");
        let end = off.checked_add(sz).expect("section slice overflow");
        assert!(end <= data.len(), "{obj_path}: section {idx} out of bounds");
        &data[off..end]
    };
    let shstr_h = sec_hdr(shstrndx);
    assert_eq!(rd_u32(&data, shstr_h + 4), 3, "{obj_path}: shstrtab not SHT_STRTAB");
    let shstr = sec_slice(shstrndx);

    let mut text_idx = None;
    let mut rodata_idx = None;
    let mut rela_idx = None;
    let mut symtab_idx = None;
    let mut strtab_idx = None;
    for i in 0..shnum {
        let h = sec_hdr(i);
        let name = cstr_at(shstr, rd_u32(&data, h) as usize);
        let sh_type = rd_u32(&data, h + 4);
        let flags = rd_u64(&data, h + 8);
        let align = rd_u64(&data, h + 48);
        let entsize = rd_u64(&data, h + 56);
        match name {
            "" => {
                assert_eq!(i, 0, "{obj_path}: unnamed non-null section {i}");
                assert_eq!(sh_type, 0, "{obj_path}: section 0 not SHT_NULL");
            }
            ".text" => {
                assert!(text_idx.is_none(), "{obj_path}: duplicate .text");
                assert_eq!(sh_type, 1, "{obj_path}: .text not SHT_PROGBITS");
                assert_eq!(flags, 0x6, "{obj_path}: .text flags must be SHF_ALLOC|SHF_EXECINSTR");
                assert!(align <= 64, "{obj_path}: .text align {align} > 64");
                text_idx = Some(i);
            }
            ".rodata" => {
                assert!(rodata_idx.is_none(), "{obj_path}: duplicate .rodata");
                assert_eq!(sh_type, 1, "{obj_path}: .rodata not SHT_PROGBITS");
                assert_eq!(flags, 0x2, "{obj_path}: .rodata flags must be SHF_ALLOC only");
                assert!(align <= 64, "{obj_path}: .rodata align {align} > 64");
                rodata_idx = Some(i);
            }
            ".rela.text" => {
                assert!(rela_idx.is_none(), "{obj_path}: duplicate .rela.text");
                assert_eq!(sh_type, 4, "{obj_path}: .rela.text not SHT_RELA");
                assert_eq!(entsize, 24, "{obj_path}: .rela.text sh_entsize != 24");
                rela_idx = Some(i);
            }
            ".symtab" => {
                assert!(symtab_idx.is_none(), "{obj_path}: duplicate .symtab");
                assert_eq!(sh_type, 2, "{obj_path}: .symtab not SHT_SYMTAB");
                assert_eq!(entsize, 24, "{obj_path}: .symtab sh_entsize != 24");
                symtab_idx = Some(i);
            }
            ".strtab" => {
                assert!(strtab_idx.is_none(), "{obj_path}: duplicate .strtab");
                assert_eq!(sh_type, 3, "{obj_path}: .strtab not SHT_STRTAB");
                strtab_idx = Some(i);
            }
            ".shstrtab" => {
                assert_eq!(i, shstrndx, "{obj_path}: .shstrtab index mismatch");
                assert_eq!(flags & 0x7, 0, "{obj_path}: unexpected A/W/X flag on .shstrtab");
            }
            ".ode.ocl" | ".note.GNU-stack" => {
                assert_eq!(sh_type, 1, "{obj_path}: {name} not SHT_PROGBITS");
                assert_eq!(flags & 0x7, 0, "{obj_path}: unexpected A/W/X flag on {name}");
            }
            other => panic!("{obj_path}: unexpected ELF section {other}"),
        }
    }
    let text_idx = text_idx.expect("missing .text");
    let symtab_idx = symtab_idx.expect("missing .symtab");
    let strtab_idx = strtab_idx.expect("missing .strtab");
    assert_eq!(
        rd_u32(&data, sec_hdr(symtab_idx) + 40) as usize,
        strtab_idx,
        "{obj_path}: .symtab sh_link != .strtab"
    );
    if let Some(ri) = rela_idx {
        let rh = sec_hdr(ri);
        assert_eq!(rd_u32(&data, rh + 40) as usize, symtab_idx, "{obj_path}: .rela.text sh_link != .symtab");
        assert_eq!(rd_u32(&data, rh + 44) as usize, text_idx, "{obj_path}: .rela.text sh_info != .text");
    }

    let mut text = sec_slice(text_idx).to_vec();
    let rodata = rodata_idx.map(sec_slice).unwrap_or(&[]);
    let symtab = sec_slice(symtab_idx);
    let strtab = sec_slice(strtab_idx);
    assert_eq!(symtab.len() % 24, 0);
    let n_syms = symtab.len() / 24;

    let expected_sym = format!("ode_{expect_contract}");
    let mut export_span: Option<(usize, usize)> = None;
    for si in 0..n_syms {
        let o = si * 24;
        let name = cstr_at(strtab, rd_u32(symtab, o) as usize);
        let st_info = symtab[o + 4];
        let bind = st_info >> 4;
        let st_type = st_info & 0x0f;
        let shndx = usize::from(rd_u16(symtab, o + 6));
        let val = usize::try_from(rd_u64(symtab, o + 8)).expect("st_value overflow");
        let sz = usize::try_from(rd_u64(symtab, o + 16)).expect("st_size overflow");
        if shndx == 0 && si != 0 {
            panic!("{obj_path}: undefined external symbol {name}");
        }
        if bind != 0 && shndx != 0 {
            assert_eq!(bind, 1, "{obj_path}: unexpected non-global binding {bind} on {name}");
            assert_eq!(st_type, 2, "{obj_path}: exported symbol {name} not STT_FUNC");
            assert_eq!(name, expected_sym, "{obj_path}: unexpected global symbol {name}");
            assert_eq!(shndx, text_idx, "{obj_path}: exported symbol not in .text");
            let end = val.checked_add(sz).expect("export span overflow");
            assert!(sz > 0 && val < text.len() && end <= text.len(), "{obj_path}: export span out of .text");
            assert!(export_span.is_none(), "{obj_path}: duplicate global export {name}");
            export_span = Some((val, sz));
        }
    }
    let (export_off, export_sz) =
        export_span.unwrap_or_else(|| panic!("{obj_path}: missing {expected_sym}"));

    let ro_base = text.len().checked_add(63).expect("ro_base overflow") & !63;
    if let Some(ri) = rela_idx {
        let rela = sec_slice(ri);
        assert_eq!(rela.len() % 24, 0);
        let mut patched: Vec<(usize, usize)> = Vec::with_capacity(rela.len() / 24);
        for off in (0..rela.len()).step_by(24) {
            let r_off = usize::try_from(rd_u64(rela, off)).expect("r_off overflow");
            let r_end = r_off.checked_add(4).expect("r_end overflow");
            assert!(r_end <= text.len(), "{obj_path}: reloc site {r_off} out of .text");
            for &(p0, p1) in &patched {
                assert!(r_end <= p0 || r_off >= p1, "{obj_path}: overlapping reloc at {r_off}");
            }
            patched.push((r_off, r_end));

            let r_info = rd_u64(rela, off + 8);
            let r_add = i128::from(rd_i64(rela, off + 16));
            let si = usize::try_from(r_info >> 32).expect("sym idx overflow");
            assert!(si < n_syms, "{obj_path}: reloc symbol index {si} out of range");
            let r_type = (r_info & 0xFFFF_FFFF) as u32;
            let so = si * 24;
            let shndx = usize::from(rd_u16(symtab, so + 6));
            let sym_val = i128::from(rd_u64(symtab, so + 8));
            if is_x86 {
                assert!(r_off >= 1, "{obj_path}: x86 reloc at offset 0");
                let prev = text[r_off - 1];
                let target_off: i128 = match (r_type, shndx) {
                    (4, s) if s == text_idx => {
                        assert!(
                            prev == 0xe8 || prev == 0xe9,
                            "{obj_path}: x86 PLT32 reloc at {r_off} not CALL/JMP (opcode 0x{prev:02x})"
                        );
                        let eff = sym_val + r_add + 4;
                        assert!(
                            eff >= 0 && eff < (text.len() as i128),
                            "{obj_path}: x86 call/jmp target {eff} out of .text"
                        );
                        sym_val
                    }
                    (2, s) if Some(s) == rodata_idx => {
                        assert_eq!(
                            prev & 0xc7,
                            0x05,
                            "{obj_path}: x86 PC32 reloc at {r_off} not RIP-relative ModRM (0x{prev:02x})"
                        );
                        let eff = sym_val + r_add + 4;
                        assert!(
                            eff >= 0 && eff < (rodata.len() as i128),
                            "{obj_path}: x86 rodata target {eff} out of .rodata"
                        );
                        (ro_base as i128) + sym_val
                    }
                    _ => panic!("{obj_path}: unsupported x86 reloc type={r_type} shndx={shndx}"),
                };
                let rel = target_off + r_add - (r_off as i128);
                let rel32 = i32::try_from(rel).expect("x86 rel32 overflow");
                text[r_off..r_end].copy_from_slice(&rel32.to_le_bytes());
            } else {
                assert_eq!(r_off & 3, 0, "{obj_path}: unaligned arm64 reloc offset {r_off}");
                assert!(
                    (r_type == 282 || r_type == 283) && shndx == text_idx,
                    "{obj_path}: unsupported arm64 reloc type={r_type} shndx={shndx}"
                );
                let w = rd_u32(&text, r_off);
                let op = w >> 26;
                let want_op = if r_type == 283 { 0x25 } else { 0x05 };
                assert_eq!(
                    op, want_op,
                    "{obj_path}: arm64 reloc type {r_type} at {r_off} opcode 0x{op:02x} != 0x{want_op:02x}"
                );
                let eff = sym_val + r_add;
                assert!(
                    eff >= 0 && eff < (text.len() as i128) && (eff & 3) == 0,
                    "{obj_path}: arm64 branch target {eff} invalid"
                );
                let disp = eff - (r_off as i128);
                assert_eq!(disp & 3, 0, "{obj_path}: unaligned arm64 branch reloc");
                let imm26 = disp >> 2;
                assert!((-(1i128 << 25)..(1i128 << 25)).contains(&imm26), "arm64 branch26 overflow");
                let patched_w = (w & 0xFC00_0000) | ((imm26 as u32) & 0x03FF_FFFF);
                text[r_off..r_end].copy_from_slice(&patched_w.to_le_bytes());
            }
        }
    }

    let is_apple = env::var("CARGO_CFG_TARGET_VENDOR").as_deref() == Ok("apple");
    let asm_sym = if is_apple { format!("_{c_symbol}") } else { c_symbol.to_string() };
    let mut asm = String::with_capacity(text.len() * 6 + rodata.len() * 6 + 256);
    asm.push_str(&format!("// Generated directly from audited {obj_path} (contract {expect_contract})\n"));
    asm.push_str(".text\n.p2align 6\n");
    let emit_bytes = |out: &mut String, bytes: &[u8]| {
        for chunk in bytes.chunks(16) {
            out.push_str("  .byte ");
            for (i, b) in chunk.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                use std::fmt::Write;
                let _ = write!(out, "0x{b:02x}");
            }
            out.push('\n');
        }
    };
    emit_bytes(&mut asm, &text[..export_off]);
    asm.push_str(&format!(".globl {asm_sym}\n"));
    if !is_apple {
        asm.push_str(&format!(".type {asm_sym}, @function\n"));
    }
    asm.push_str(&format!("{asm_sym}:\n"));
    emit_bytes(&mut asm, &text[export_off..]);
    if !is_apple {
        asm.push_str(&format!(".size {asm_sym}, {export_sz}\n"));
    }
    if !rodata.is_empty() {
        let pad = ro_base - text.len();
        if pad > 0 {
            emit_bytes(&mut asm, &vec![0u8; pad]);
        }
        emit_bytes(&mut asm, rodata);
    }
    if !is_apple {
        asm.push_str(".section .note.GNU-stack,\"\",@progbits\n");
    }

    let out_path = out_dir.join(format!("{c_symbol}.S"));
    std::fs::write(&out_path, asm)
        .unwrap_or_else(|e| panic!("ode-verified: failed to write {out_path:?}: {e}"));
    out_path
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The supported targets, and every other one stopped here, before
    // anything is built: a build elsewhere would run code no machine of
    // ours tests, where official BLAKE3 supports it (#160, #180).
    let var = |name: &str| env::var(name).unwrap_or_default();
    let target = var("TARGET");
    let (arch, os) = (var("CARGO_CFG_TARGET_ARCH"), var("CARGO_CFG_TARGET_OS"));
    // Pointers of 64 bits too: the 64-bit architectures have targets with
    // pointers of 32 (x86_64-unknown-linux-gnux32,
    // aarch64-unknown-linux-gnu_ilp32), where this library's sizes, which
    // are checked for 64 bits, would wrap. Reject arm64e (pointer-auth ABI,
    // untested here) explicitly rather than letting arch == "aarch64" pass it.
    let supported = var("CARGO_CFG_TARGET_ENDIAN") == "little"
        && var("CARGO_CFG_TARGET_POINTER_WIDTH") == "64"
        && !target.starts_with("arm64e-")
        && match arch.as_str() {
            "x86_64" => os == "linux",
            "aarch64" => os == "linux" || os == "macos",
            _ => false,
        };
    assert!(
        supported,
        "blake3-servil runs on x86-64 Linux and on 64-bit Arm Linux and macOS; for {target}, use official BLAKE3 (https://github.com/BLAKE3-team/BLAKE3)",
    );
    // If CFLAGS (or any cc-supported target/host-scoped CFLAGS variant) is set,
    // make sure LTO is disabled by appending -fno-lto. (We can't do this with
    // .flag() later on, because CFLAGS takes precedence.) Any mismatch between
    // the C compiler and the Rust linker can cause linker errors in our C
    // intrinsics implementations if LTO is enabled. See
    // https://github.com/BLAKE3-team/BLAKE3/issues/550.
    let target_u = target.replace(['-', '.'], "_");
    for name in [String::from("CFLAGS"), String::from("HOST_CFLAGS"), String::from("TARGET_CFLAGS"), format!("CFLAGS_{target}"), format!("CFLAGS_{target_u}")] {
        if let Some(mut flags) = env::var_os(&name) {
            flags.push(" -fno-lto");
            // Sound: this build script runs single-threaded before invoking `cc`.
            unsafe {
                env::set_var(&name, flags);
            }
        }
    }

    // As of Rust 1.80, unrecognized config names are warnings. Give Cargo all of our config names.
    // `shuttle` gates tests/shuttle_*.rs (RUSTFLAGS="--cfg shuttle"); the
    // library compiles the same either way.
    let all_cfgs = ["blake3_sse41_ffi", "blake3_avx2_ffi", "blake3_avx512_ffi", "blake3_neon", "blake3_sme2", "blake3_has_std", "shuttle"];
    for cfg_name in all_cfgs {
        // https://doc.rust-lang.org/cargo/reference/build-scripts.html#outputs-of-the-build-script
        println!("cargo::rustc-check-cfg=cfg({cfg_name}, values(none()))");
    }

    let ode_verified = env::var_os("CARGO_FEATURE_ODE_VERIFIED").is_some();

    if is_x86_64() {
        if ode_verified {
            let mut build = new_build();
            for (obj, prf, contract, sym) in [
                ("c/ode/blake3_ode_x86_64.o", "c/ode/blake3_ode_x86_64.proof", ODE_CONTRACT_X86_64, "blake3_servil_ode_hashr"),
                ("c/ode/blake3_ode_cv_finalize_x86_64.o", "c/ode/blake3_ode_cv_finalize_x86_64.proof", ODE_CONTRACT_CV_FINALIZE, "blake3_servil_ode_cv_finalize_x86_64"),
                ("c/ode/blake3_ode_xof_x86_64.o", "c/ode/blake3_ode_xof_x86_64.proof", ODE_CONTRACT_XOF, "blake3_servil_ode_compress_xof_x86_64"),
                ("c/ode/blake3_ode_ct_eq_x86_64.o", "c/ode/blake3_ode_ct_eq_x86_64.proof", ODE_CONTRACT_CT_EQ, "blake3_servil_ode_ct_bytes_eq_x86_64"),
            ] {
                build.file(build_verified_ode_asm(obj, prf, contract, sym, true));
            }
            build.compile("blake3_ode_x86_64_assembly");
        } else {
            assert_assembles_x86();
            build_sse41_avx2_assembly();
            build_avx512_assembly();
        }
    }

    if is_aarch64() {
        if ode_verified {
            let mut build = new_build();
            for (obj, prf, contract, sym) in [
                ("c/ode/blake3_ode_aarch64.o", "c/ode/blake3_ode_aarch64.proof", ODE_CONTRACT_AARCH64, "blake3_servil_ode_hashr_arm64"),
                ("c/ode/blake3_ode_cv_finalize_aarch64.o", "c/ode/blake3_ode_cv_finalize_aarch64.proof", ODE_CONTRACT_CV_FINALIZE, "blake3_servil_ode_cv_finalize_aarch64"),
                ("c/ode/blake3_ode_xof_aarch64.o", "c/ode/blake3_ode_xof_aarch64.proof", ODE_CONTRACT_XOF, "blake3_servil_ode_compress_xof_aarch64"),
                ("c/ode/blake3_ode_ct_eq_aarch64.o", "c/ode/blake3_ode_ct_eq_aarch64.proof", ODE_CONTRACT_CT_EQ, "blake3_servil_ode_ct_bytes_eq_aarch64"),
            ] {
                build.file(build_verified_ode_asm(obj, prf, contract, sym, false));
            }
            build.compile("blake3_ode_aarch64_assembly");
        } else {
            println!("cargo::rustc-cfg=blake3_neon");
            assert_assembles_sha3();
            build_neon_hybrid_assembly();

            // SME2 sits on top of NEON: the SME2 wrapper falls back to NEON for
            // inputs that don't fill a group of sixteen. It is built on every
            // AArch64 target with NEON enabled and runtime detection (Apple
            // platforms and Linux, the same cfg as platform.rs's sme2_reported)
            // whose C compiler assembles SME2.
            // Platform::detect() selects the SME2 kernels when the CPU reports
            // SME2 with 512-bit streaming vectors and the NEON hybrids otherwise.
            let target_vendor = env::var("CARGO_CFG_TARGET_VENDOR").unwrap_or_default();
            let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
            if target_vendor == "apple" || target_os == "linux" {
                if c_compiler_supports_sme2() {
                    build_sme2_assembly();
                }
            }
        }
    }

    // Track compiler/flag/archiver variables matching cc's lookup order
    // (plain, HOST_*, TARGET_*, *_<target>, *_<normalized target>) without
    // triggering rebuilds on unrelated environment changes like $PATH.
    for prefix in ["CC", "CFLAGS", "AR"] {
        println!("cargo::rerun-if-env-changed={prefix}");
        println!("cargo::rerun-if-env-changed=HOST_{prefix}");
        println!("cargo::rerun-if-env-changed=TARGET_{prefix}");
        println!("cargo::rerun-if-env-changed={prefix}_{target}");
        println!("cargo::rerun-if-env-changed={prefix}_{target_u}");
    }
    println!("cargo::rerun-if-env-changed=CRATE_CC_NO_DEFAULTS");

    // Ditto for source files, though these shouldn't change as often.
    for file in std::fs::read_dir("c")? {
        println!("cargo::rerun-if-changed={}", file?.path().to_str().expect("utf-8"));
    }

    Ok(())
}
