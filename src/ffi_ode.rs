//! FFI bridge to the Lean-4 and `ode-verify2` verified single-threaded BLAKE3
//! machine code produced by Ode (`samshackleton-tech/ode`):
//! - One-shot hashing: `blake3_servil_ode_hashr` (x86-64, 19 functions,
//!   AVX-512 16/32-way + SSE4.1) and `blake3_servil_ode_hashr_arm64` (AArch64,
//!   16 functions, ARMv8.2-A+SHA3 `xar.2d` dup-layout + baseline NEON fallback).
//! - Incremental `CvStack` finalization: `blake3_servil_ode_cv_finalize_{x86_64,aarch64}`
//!   (5 functions, contract `2fvrynj4gxf4usc5ev6cfcaivy4veo6lchlhbweizp7vnuqsjrga`).
//! - XOF root output block: `blake3_servil_ode_compress_xof_{x86_64,aarch64}`
//!   (1 function, `stack 0`, `trace depends on nothing`, contract
//!   `2v2aqim2fioddfbyx53eutgpnbk3463zm4i5nzzjxj3tqlmgv32a`).
//! - Constant-time 32-byte digest comparison: `blake3_servil_ode_ct_bytes_eq_{x86_64,aarch64}`
//!   (1 function, `stack 0`, `trace depends on n`, contract
//!   `rpxfmeixumkaoep4wemhcysirkt7uciujxzihzc4m6obijc7bvmq`).

use crate::{CVWords, Hash, OUT_LEN, platform::Platform};

#[cfg(target_arch = "x86_64")]
unsafe extern "C" {
    fn blake3_servil_ode_hashr(
        out: *mut u8,
        input: *const u8,
        len: usize,
        key: *const u32,
        flags: u8,
        plat: u64,
    );
    fn blake3_servil_ode_cv_finalize_x86_64(
        acc: *mut u8,
        stack: *const u8,
        n: u64,
        top: u64,
        kf: *const OdeKeyed,
        budget: u64,
    );
    fn blake3_servil_ode_compress_xof_x86_64(
        out: *mut u8,
        cv: *const u32,
        block: *const u8,
        block_len: u64,
        counter: u64,
        flags: u64,
    );
    fn blake3_servil_ode_ct_bytes_eq_x86_64(a: *const u8, b: *const u8, n: u64) -> u64;
}

#[cfg(target_arch = "aarch64")]
unsafe extern "C" {
    fn blake3_servil_ode_hashr_arm64(
        out: *mut u8,
        input: *const u8,
        len: usize,
        key: *const u32,
        flags: u8,
        plat: u64,
    );
    fn blake3_servil_ode_cv_finalize_aarch64(
        acc: *mut u8,
        stack: *const u8,
        n: u64,
        top: u64,
        kf: *const OdeKeyed,
        budget: u64,
    );
    fn blake3_servil_ode_compress_xof_aarch64(
        out: *mut u8,
        cv: *const u32,
        block: *const u8,
        block_len: u64,
        counter: u64,
        flags: u64,
    );
    fn blake3_servil_ode_ct_bytes_eq_aarch64(a: *const u8, b: *const u8, n: u64) -> u64;
}

/// Layout matching `b3.keyed` (40 bytes): 8 little-endian key words at offset 0
/// and domain flags byte in the low byte of the 64-bit word at offset 32.
#[repr(C)]
struct OdeKeyed {
    key: [u32; 8],
    flags: u64,
}

static EMPTY_INPUT: [u8; 1] = [0];

#[cfg(target_arch = "aarch64")]
#[inline]
fn aarch64_sha3_detected() -> bool {
    #[cfg(feature = "std")]
    {
        std::arch::is_aarch64_feature_detected!("sha3")
    }
    #[cfg(not(feature = "std"))]
    {
        cfg!(target_feature = "sha3")
    }
}

/// Hash `input` in one call using the Lean-4-verified Ode machine code for the
/// current target architecture.
#[inline]
pub(crate) fn hash(input: &[u8], key: &CVWords, flags: u8, platform: Platform) -> Hash {
    let mut out = [0u8; OUT_LEN];
    let in_ptr = if input.is_empty() { EMPTY_INPUT.as_ptr() } else { input.as_ptr() };

    #[cfg(target_arch = "x86_64")]
    {
        let _ = platform;
        let plat: u64 = if crate::platform::avx512_detected() { 5 } else { 3 };
        // Sound: `out` is a fresh stack 32-byte array disjoint from `input` and
        // `key`; `input` is valid for `input.len()` bytes; `key` is a 32-byte
        // `[u32; 8]`; `plat == 5` only when AVX-512 has been detected.
        unsafe {
            blake3_servil_ode_hashr(out.as_mut_ptr(), in_ptr, input.len(), key.as_ptr(), flags, plat);
        }
    }

    #[cfg(target_arch = "aarch64")]
    {
        let _ = platform;
        let plat: u64 = if aarch64_sha3_detected() { 1 } else { 0 };
        // Sound: `out` is a fresh stack 32-byte array disjoint from `input` and
        // `key`; `input` is valid for `input.len()` bytes; `key` is a 32-byte
        // `[u32; 8]`; `plat == 1` only when FEAT_SHA3 (`xar`) has been detected.
        unsafe {
            blake3_servil_ode_hashr_arm64(out.as_mut_ptr(), in_ptr, input.len(), key.as_ptr(), flags, plat);
        }
    }

    Hash(out)
}

/// Fold a non-empty `CvStack` (`1 <= stack_cvs.len() <= 54`) together with
/// `cur_cv` into the final root [`Hash`] using the Lean-4 and `ode-verify2`
/// verified `cv_finalize` machine code
/// (`2fvrynj4gxf4usc5ev6cfcaivy4veo6lchlhbweizp7vnuqsjrga`).
#[inline]
pub(crate) fn finalize_cv_stack(
    stack_cvs: &[[u8; OUT_LEN]],
    mut cur_cv: [u8; OUT_LEN],
    key: &CVWords,
    flags: u8,
) -> Hash {
    let top = stack_cvs.len();
    assert!((1..=54).contains(&top), "ode cv_finalize requires 1 <= top <= 54, got {top}");
    let kf = OdeKeyed { key: *key, flags: flags as u64 };
    // `budget >= 2` and `budget / 2` stays `>= 4` across all `top - 1` recursive
    // merges so `cv_finalize` folds every level down to `stack_cvs[0]` with ROOT.
    let budget: u64 = if top == 1 { 2 } else { 1u64 << (top as u32) };
    let n_bytes = (top * OUT_LEN) as u64;

    #[cfg(target_arch = "x86_64")]
    unsafe {
        blake3_servil_ode_cv_finalize_x86_64(
            cur_cv.as_mut_ptr(),
            stack_cvs.as_ptr().cast::<u8>(),
            n_bytes,
            top as u64,
            &kf,
            budget,
        );
    }

    #[cfg(target_arch = "aarch64")]
    unsafe {
        blake3_servil_ode_cv_finalize_aarch64(
            cur_cv.as_mut_ptr(),
            stack_cvs.as_ptr().cast::<u8>(),
            n_bytes,
            top as u64,
            &kf,
            budget,
        );
    }

    Hash(cur_cv)
}

/// Produce one 64-byte BLAKE3 XOF root output block using the Lean-4 and
/// `ode-verify2` verified machine code
/// (`2v2aqim2fioddfbyx53eutgpnbk3463zm4i5nzzjxj3tqlmgv32a`, `stack 0`,
/// `trace depends on nothing`).
#[inline]
pub(crate) fn compress_xof(
    cv: &CVWords,
    block: &[u8; crate::BLOCK_LEN],
    block_len: u8,
    counter: u64,
    flags: u8,
) -> [u8; 2 * OUT_LEN] {
    let mut out = [0u8; 2 * OUT_LEN];

    #[cfg(target_arch = "x86_64")]
    // Sound: `out` is a fresh 64-byte stack array disjoint from `cv` (32 bytes)
    // and `block` (64 bytes); the verified contract holds for all scalar inputs.
    unsafe {
        blake3_servil_ode_compress_xof_x86_64(
            out.as_mut_ptr(),
            cv.as_ptr(),
            block.as_ptr(),
            block_len as u64,
            counter,
            flags as u64,
        );
    }

    #[cfg(target_arch = "aarch64")]
    // Sound: `out` is a fresh 64-byte stack array disjoint from `cv` (32 bytes)
    // and `block` (64 bytes); the verified contract holds for all scalar inputs.
    unsafe {
        blake3_servil_ode_compress_xof_aarch64(
            out.as_mut_ptr(),
            cv.as_ptr(),
            block.as_ptr(),
            block_len as u64,
            counter,
            flags as u64,
        );
    }

    out
}

/// Compress one 64-byte block into `cv` in place using the first 32 bytes of
/// the Lean-4 and `ode-verify2` verified `compress_xof` machine code
/// (`2v2aqim2fioddfbyx53eutgpnbk3463zm4i5nzzjxj3tqlmgv32a`, `stack 0`,
/// `trace depends on nothing`).
#[inline]
pub(crate) fn compress_in_place(
    cv: &mut CVWords,
    block: &[u8; crate::BLOCK_LEN],
    block_len: u8,
    counter: u64,
    flags: u8,
) {
    let out = compress_xof(cv, block, block_len, counter, flags);
    for (dst, chunk) in cv.iter_mut().zip(out[..OUT_LEN].chunks_exact(4)) {
        *dst = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
    }
}

/// Compress `count` consecutive 64-byte blocks of one chunk into `cv` in place
/// via the verified `compress_in_place` kernel (`flags | flags_start` on the
/// first block, `flags` on the remaining blocks).
#[inline]
pub(crate) fn compress_blocks(
    cv: &mut CVWords,
    blocks: &[u8],
    count: usize,
    counter: u64,
    flags: u8,
    flags_start: u8,
) {
    let mut block_flags = flags | flags_start;
    for block in blocks[..count * crate::BLOCK_LEN].chunks_exact(crate::BLOCK_LEN) {
        let arr: &[u8; crate::BLOCK_LEN] = block.try_into().unwrap();
        compress_in_place(cv, arr, crate::BLOCK_LEN as u8, counter, block_flags);
        block_flags = flags;
    }
}

/// Hash a slice of fixed-size `N`-byte inputs (`N` a positive multiple of
/// `BLOCK_LEN`) into `out` using only the verified `compress_in_place` kernel.
pub(crate) fn hash_many<const N: usize>(
    inputs: &[&[u8; N]],
    key: &CVWords,
    mut counter: u64,
    increment_counter: crate::IncrementCounter,
    flags: u8,
    flags_start: u8,
    flags_end: u8,
    out: &mut [u8],
) {
    assert!(
        N > 0 && N % crate::BLOCK_LEN == 0,
        "hash_many requires N > 0 and N % BLOCK_LEN == 0, got {N}"
    );
    let need_out = inputs
        .len()
        .checked_mul(OUT_LEN)
        .expect("hash_many output length overflow");
    assert!(
        out.len() >= need_out,
        "hash_many output buffer too small: {} < {need_out}",
        out.len()
    );
    let n_blocks = N / crate::BLOCK_LEN;
    for (input, out_cv) in inputs.iter().zip(out.chunks_exact_mut(OUT_LEN)) {
        let mut cv = *key;
        for (bi, block) in input.chunks_exact(crate::BLOCK_LEN).enumerate() {
            let mut bf = flags;
            if bi == 0 {
                bf |= flags_start;
            }
            if bi + 1 == n_blocks {
                bf |= flags_end;
            }
            let arr: &[u8; crate::BLOCK_LEN] = block.try_into().unwrap();
            compress_in_place(&mut cv, arr, crate::BLOCK_LEN as u8, counter, bf);
        }
        for (dst, &w) in out_cv.chunks_exact_mut(4).zip(cv.iter()) {
            dst.copy_from_slice(&w.to_le_bytes());
        }
        if increment_counter.yes() {
            counter = counter.wrapping_add(1);
        }
    }
}

/// Constant-time 32-byte digest comparison backed by the Lean-4 and
/// `ode-verify2` verified `ct_bytes_eq` machine code
/// (`rpxfmeixumkaoep4wemhcysirkt7uciujxzihzc4m6obijc7bvmq`, `stack 0`,
/// `trace depends on n` only).
#[inline]
pub(crate) fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    #[cfg(target_arch = "x86_64")]
    // Sound: `a` and `b` each point to 32 readable bytes.
    let res = unsafe { blake3_servil_ode_ct_bytes_eq_x86_64(a.as_ptr(), b.as_ptr(), 32) };

    #[cfg(target_arch = "aarch64")]
    // Sound: `a` and `b` each point to 32 readable bytes.
    let res = unsafe { blake3_servil_ode_ct_bytes_eq_aarch64(a.as_ptr(), b.as_ptr(), 32) };

    res == 1
}

#[cfg(all(test, feature = "std"))]
mod test {
    use crate::{Mode, convenience};

    #[test]
    fn ode_verified_matches_official_blake3_all_modes_and_boundaries() {
        crate::initialize();
        let max_len = 1024 * 1024 + 7;
        let mut buf = vec![0u8; max_len + 13];
        for (i, b) in buf.iter_mut().enumerate() {
            *b = (i % 251) as u8;
        }
        let key = [0x42u8; 32];
        let ctx = "ode-verified BLAKE3 integration test 2026-11-24";
        let lens = [
            0, 1, 2, 3, 63, 64, 65, 127, 128, 1023, 1024, 1025, 2047, 2048, 2049,
            3072, 4096, 8192, 16384, 16385, 32767, 32768, 32769, 65535, 65536, 65537,
            131071, 131072, 131073, 262144, 1048576, max_len,
        ];
        for &len in &lens {
            // Unaligned offset (+3) to exercise arbitrary alignment
            let slice = &buf[3..3 + len];
            let got_plain = convenience::hash(slice);
            let want_plain = blake3::hash(slice);
            assert_eq!(got_plain.as_bytes(), want_plain.as_bytes(), "plain len={len}");

            let got_keyed = convenience::hash_with(Mode::Keyed(&key), slice);
            let want_keyed = blake3::keyed_hash(&key, slice);
            assert_eq!(got_keyed.as_bytes(), want_keyed.as_bytes(), "keyed len={len}");

            let got_dk = convenience::hash_with(Mode::DeriveKey(ctx), slice);
            let want_dk = blake3::derive_key(ctx, slice);
            assert_eq!(got_dk.as_bytes(), &want_dk, "derive_key len={len}");

            #[cfg(target_arch = "aarch64")]
            {
                let in_ptr = if slice.is_empty() { super::EMPTY_INPUT.as_ptr() } else { slice.as_ptr() };
                let mut o_base = [0u8; super::OUT_LEN];
                unsafe {
                    super::blake3_servil_ode_hashr_arm64(o_base.as_mut_ptr(), in_ptr, slice.len(), crate::IV.as_ptr(), 0, 0);
                }
                assert_eq!(&o_base, want_plain.as_bytes(), "aarch64 plat=0 fallback len={len}");
            }
        }
    }

    #[test]
    fn ode_verified_incremental_cv_finalize_matches_official_blake3() {
        crate::initialize();
        let max_len = 512 * 1024 + 137;
        let mut buf = vec![0u8; max_len];
        for (i, b) in buf.iter_mut().enumerate() {
            *b = ((i * 37 + 11) % 251) as u8;
        }
        let key = [0x99u8; 32];
        let ctx = "ode-verified cv_finalize test 2026-11-26";
        // Lengths and piece schedules exercising stack depths 1..=10, empty & non-empty chunks,
        // deferred wide rows, and repeated non-destructive finalize() calls.
        let schedules: &[&[usize]] = &[
            &[16384],
            &[16384, 16384],
            &[16384, 16384, 16384],
            &[16384, 1024],
            &[16384, 16384, 17],
            &[32768, 16384, 8192, 4096, 2048, 1024, 513],
            &[65536, 32768, 16384, 16384, 16384, 777],
            &[131072, 65536, 32768, 16384, 16384],
            &[262144, 131072, 65536, 32768, 16384, 137],
        ];
        for sched in schedules {
            for mode in [Mode::Plain, Mode::Keyed(&key), Mode::DeriveKey(ctx)] {
                let mut h = convenience::Hasher::new(mode, None);
                let mut ref_h = match mode {
                    Mode::Plain => blake3::Hasher::new(),
                    Mode::Keyed(k) => blake3::Hasher::new_keyed(k),
                    Mode::DeriveKey(c) => blake3::Hasher::new_derive_key(c),
                    _ => unreachable!(),
                };
                let mut off = 0usize;
                for &sz in *sched {
                    h.update(&buf[off..off + sz]);
                    ref_h.update(&buf[off..off + sz]);
                    off += sz;
                    assert_eq!(h.finalize().as_bytes(), ref_h.finalize().as_bytes(), "sched={sched:?} off={off}");
                }
            }
        }
    }

    #[test]
    fn ode_verified_xof_and_ct_eq_match_official_blake3() {
        crate::initialize();
        let key = [0x5Au8; 32];
        let ctx = "ode-verified XOF and ct_eq test 2026-12-02";
        let mut msg = vec![0u8; 4099];
        for (i, b) in msg.iter_mut().enumerate() {
            *b = ((i * 29 + 7) % 251) as u8;
        }
        for &len in &[0usize, 1, 63, 64, 65, 1024, 2048, 4099] {
            for mode in [Mode::Plain, Mode::Keyed(&key), Mode::DeriveKey(ctx)] {
                let mut h = convenience::Hasher::new(mode, None);
                h.update(&msg[..len]);
                let mut r = h.finalize_xof();

                let mut ref_h = match mode {
                    Mode::Plain => blake3::Hasher::new(),
                    Mode::Keyed(k) => blake3::Hasher::new_keyed(k),
                    Mode::DeriveKey(c) => blake3::Hasher::new_derive_key(c),
                    _ => unreachable!(),
                };
                ref_h.update(&msg[..len]);
                let mut ref_r = ref_h.finalize_xof();

                let mut got = [0u8; 317];
                let mut want = [0u8; 317];
                r.fill(&mut got);
                ref_r.fill(&mut want);
                assert_eq!(got, want, "xof fill len={len}");

                for &pos in &[0u64, 63, 64, 127, 128, 1024, 65536] {
                    r.set_position(pos);
                    ref_r.set_position(pos);
                    let mut g2 = [0u8; 97];
                    let mut w2 = [0u8; 97];
                    r.fill(&mut g2);
                    ref_r.fill(&mut w2);
                    assert_eq!(g2, w2, "xof seek len={len} pos={pos}");
                }
            }
        }

        // Exhaustive single-bit flip check across all 256 bits of a 32-byte digest
        let base = convenience::hash(&msg);
        assert_eq!(base, base);
        assert_eq!(base, *base.as_bytes());
        for byte_idx in 0..32 {
            for bit in 0..8 {
                let mut flipped = *base.as_bytes();
                flipped[byte_idx] ^= 1u8 << bit;
                assert_ne!(base, crate::Hash::from_bytes(flipped), "byte={byte_idx} bit={bit}");
                assert_ne!(base, flipped);
            }
        }
    }

    #[test]
    fn ode_verified_incremental_blocks_match_official_blake3() {
        crate::initialize();
        let mut msg = vec![0u8; 4096 + 173];
        for (i, b) in msg.iter_mut().enumerate() {
            *b = ((i * 53 + 19) % 251) as u8;
        }
        let key = [0xC3u8; 32];
        let ctx = "ode-verified incremental blocks test 2026-12-02";
        // Fine-grained piece sizes exercising single-block `compress_in_place`,
        // multi-block `compress_blocks`, partial-chunk buffers, and `Output::root_hash`.
        let steps: &[usize] = &[1, 3, 7, 17, 63, 64, 65, 127, 128, 255, 513, 1023, 1024, 1025];
        for &step in steps {
            for mode in [Mode::Plain, Mode::Keyed(&key), Mode::DeriveKey(ctx)] {
                let mut h = convenience::Hasher::new(mode, None);
                let mut ref_h = match mode {
                    Mode::Plain => blake3::Hasher::new(),
                    Mode::Keyed(k) => blake3::Hasher::new_keyed(k),
                    Mode::DeriveKey(c) => blake3::Hasher::new_derive_key(c),
                    _ => unreachable!(),
                };
                for chunk in msg.chunks(step) {
                    h.update(chunk);
                    ref_h.update(chunk);
                }
                assert_eq!(h.finalize().as_bytes(), ref_h.finalize().as_bytes(), "step={step}");
            }
        }
        // Direct check of `compress_in_place` and `compress_blocks` against `Platform`
        let plat = crate::platform::Platform::detect();
        let mut cv_ode = *crate::IV;
        let mut cv_ref = *crate::IV;
        let blk: [u8; 64] = msg[..64].try_into().unwrap();
        super::compress_in_place(&mut cv_ode, &blk, 64, 7, crate::CHUNK_START);
        plat.compress_in_place(&mut cv_ref, &blk, 64, 7, crate::CHUNK_START);
        assert_eq!(cv_ode, cv_ref, "compress_in_place mismatch");
        super::compress_blocks(&mut cv_ode, &msg[64..64 + 6 * 64], 6, 7, 0, crate::CHUNK_START);
        plat.compress_blocks(&mut cv_ref, &msg[64..64 + 6 * 64], 6, 7, 0, crate::CHUNK_START);
        assert_eq!(cv_ode, cv_ref, "compress_blocks mismatch");
    }
}
