/* aarch64 NEON+CRC32 kernels for the optional `native-kernels` feature.
 * AAPCS64: only caller-saved registers (x0..x17, v0..v7) are touched.
 * The f32 kernels keep two 4-lane accumulators (v0 for the first half of
 * each 8-float block, v1 for the second), feed 4-float remainders to v0,
 * and reduce with faddp so every lane is summed exactly once. Scalar tails
 * multiply and add separately (no tail FMA), matching the C11 fallback. */

    .arch armv8-a+crc
    .text
    .p2align 4

/* float asm_dot_f32(const float *a, const float *b, size_t n)
 * x0 = a, x1 = b, x2 = n, return s0. Safe on n = 0. */
    .globl asm_dot_f32
    .type asm_dot_f32, @function
asm_dot_f32:
    movi    v0.16b, #0
    movi    v1.16b, #0
    cmp     x2, #8
    b.lo    .Ldot_vec4
.Ldot_loop8:
    ldr     q4, [x0], #16
    ldr     q5, [x1], #16
    fmla    v0.4s, v4.4s, v5.4s
    ldr     q6, [x0], #16
    ldr     q7, [x1], #16
    fmla    v1.4s, v6.4s, v7.4s
    subs    x2, x2, #8
    cmp     x2, #8
    b.hs    .Ldot_loop8
.Ldot_vec4:
    cmp     x2, #4
    b.lo    .Ldot_reduce
    ldr     q4, [x0], #16
    ldr     q5, [x1], #16
    fmla    v0.4s, v4.4s, v5.4s
    subs    x2, x2, #4
.Ldot_reduce:
    faddp   v0.4s, v0.4s, v1.4s
    faddp   v0.4s, v0.4s, v0.4s
    faddp   s0, v0.2s
    cbz     x2, .Ldot_done
.Ldot_tail:
    ldr     s4, [x0], #4
    ldr     s5, [x1], #4
    fmul    s6, s4, s5
    fadd    s0, s0, s6
    subs    x2, x2, #1
    b.ne    .Ldot_tail
.Ldot_done:
    ret
    .size asm_dot_f32, .-asm_dot_f32

/* Advances x0 by x7 bytes, reads the query from x6, returns w8. */
    .macro dot_i8_row
    movi    v0.4s, #0
    cmp     x7, #16
    b.lo    2f
1:
    ldr     q1, [x0], #16
    ldr     q2, [x6], #16
    /* Two products of -128 by -128 would overflow a signed halfword. */
    smull   v3.8h, v1.8b, v2.8b
    smull2  v4.8h, v1.16b, v2.16b
    sadalp  v0.4s, v3.8h
    sadalp  v0.4s, v4.8h
    sub     x7, x7, #16
    cmp     x7, #16
    b.hs    1b
2:
    addv    s0, v0.4s
    fmov    w8, s0
    cbz     x7, 4f
3:
    ldrsb   w9, [x0], #1
    ldrsb   w10, [x6], #1
    madd    w8, w9, w10, w8
    subs    x7, x7, #1
    b.ne    3b
4:
    .endm

    .p2align 4
    .globl asm_dot_i8
    .type asm_dot_i8, @function
asm_dot_i8:
    mov     x6, x1
    mov     x7, x2
    dot_i8_row
    mov     w0, w8
    ret
    .size asm_dot_i8, .-asm_dot_i8

    .p2align 4
    .globl asm_dot_batch_i8
    .type asm_dot_batch_i8, @function
asm_dot_batch_i8:
    cbz     x4, .Li8_done
    fmov    s7, s0
.Li8_row:
    mov     x6, x2
    mov     x7, x3
    dot_i8_row
    ldr     s1, [x1], #4
    scvtf   s0, w8
    fmul    s1, s1, s7
    fmul    s0, s0, s1
    str     s0, [x5], #4
    subs    x4, x4, #1
    b.ne    .Li8_row
.Li8_done:
    ret
    .size asm_dot_batch_i8, .-asm_dot_batch_i8

    .p2align 4

/* float asm_norm2_f32(const float *a, size_t n)
 * x0 = a, x1 = n, return s0. Safe on n = 0. */
    .globl asm_norm2_f32
    .type asm_norm2_f32, @function
asm_norm2_f32:
    movi    v0.16b, #0
    movi    v1.16b, #0
    cmp     x1, #8
    b.lo    .Lnorm_vec4
.Lnorm_loop8:
    ldr     q4, [x0], #16
    fmla    v0.4s, v4.4s, v4.4s
    ldr     q6, [x0], #16
    fmla    v1.4s, v6.4s, v6.4s
    subs    x1, x1, #8
    cmp     x1, #8
    b.hs    .Lnorm_loop8
.Lnorm_vec4:
    cmp     x1, #4
    b.lo    .Lnorm_reduce
    ldr     q4, [x0], #16
    fmla    v0.4s, v4.4s, v4.4s
    subs    x1, x1, #4
.Lnorm_reduce:
    faddp   v0.4s, v0.4s, v1.4s
    faddp   v0.4s, v0.4s, v0.4s
    faddp   s0, v0.2s
    cbz     x1, .Lnorm_done
.Lnorm_tail:
    ldr     s4, [x0], #4
    fmul    s5, s4, s4
    fadd    s0, s0, s5
    subs    x1, x1, #1
    b.ne    .Lnorm_tail
.Lnorm_done:
    ret
    .size asm_norm2_f32, .-asm_norm2_f32

    .p2align 4

/* void asm_dot_batch_f32(const float *store, const float *query,
 *                        size_t dim, size_t count, float *out)
 * x0 = store, x1 = query, x2 = dim, x3 = count, x4 = out.
 * Computes out[r] = dot(store + r * dim, query, dim); safe on dim = 0
 * and count = 0. Only caller-saved registers are touched. */
    .globl asm_dot_batch_f32
    .type asm_dot_batch_f32, @function
asm_dot_batch_f32:
    cbz     x3, .Lbatch_done
.Lbatch_row:
    mov     x5, x1
    mov     x6, x2
    movi    v0.16b, #0
    movi    v1.16b, #0
    cmp     x6, #8
    b.lo    .Lbatch_vec4
.Lbatch_loop8:
    ldr     q4, [x0], #16
    ldr     q5, [x5], #16
    fmla    v0.4s, v4.4s, v5.4s
    ldr     q6, [x0], #16
    ldr     q7, [x5], #16
    fmla    v1.4s, v6.4s, v7.4s
    subs    x6, x6, #8
    cmp     x6, #8
    b.hs    .Lbatch_loop8
.Lbatch_vec4:
    cmp     x6, #4
    b.lo    .Lbatch_reduce
    ldr     q4, [x0], #16
    ldr     q5, [x5], #16
    fmla    v0.4s, v4.4s, v5.4s
    subs    x6, x6, #4
.Lbatch_reduce:
    faddp   v0.4s, v0.4s, v1.4s
    faddp   v0.4s, v0.4s, v0.4s
    faddp   s0, v0.2s
    cbz     x6, .Lbatch_store
.Lbatch_tail:
    ldr     s4, [x0], #4
    ldr     s5, [x5], #4
    fmul    s6, s4, s5
    fadd    s0, s0, s6
    subs    x6, x6, #1
    b.ne    .Lbatch_tail
.Lbatch_store:
    str     s0, [x4], #4
    subs    x3, x3, #1
    b.ne    .Lbatch_row
.Lbatch_done:
    ret
    .size asm_dot_batch_f32, .-asm_dot_batch_f32

    .p2align 4

/* void asm_rrf_score_batch_f64(const uint32_t *ranks, const double *weights,
 *                              const double *mults, double k, size_t n, double *out)
 * x0 = ranks, x1 = weights, x2 = mults, d0 = k, x3 = n, x4 = out.
 * out[i] = (weights[i] / (k + ranks[i])) * mults[i]; safe on n = 0.
 * ucvtf is unsigned, so the x86 signed-conversion bias is not needed. */
    .globl asm_rrf_score_batch_f64
    .type asm_rrf_score_batch_f64, @function
asm_rrf_score_batch_f64:
    dup     v5.2d, v0.d[0]
    cmp     x3, #2
    b.lo    .Lrrf_scalar_check
.Lrrf_loop2:
    ldr     d6, [x0], #8
    ushll   v6.2d, v6.2s, #0
    ucvtf   v6.2d, v6.2d
    fadd    v6.2d, v6.2d, v5.2d
    ldr     q7, [x1], #16
    fdiv    v7.2d, v7.2d, v6.2d
    ldr     q4, [x2], #16
    fmul    v7.2d, v7.2d, v4.2d
    str     q7, [x4], #16
    subs    x3, x3, #2
    cmp     x3, #2
    b.hs    .Lrrf_loop2
.Lrrf_scalar_check:
    cbz     x3, .Lrrf_done
.Lrrf_scalar:
    ldr     w6, [x0], #4
    ucvtf   d6, w6
    fadd    d6, d6, d0
    ldr     d7, [x1], #8
    fdiv    d7, d7, d6
    ldr     d4, [x2], #8
    fmul    d7, d7, d4
    str     d7, [x4], #8
    subs    x3, x3, #1
    b.ne    .Lrrf_scalar
.Lrrf_done:
    ret
    .size asm_rrf_score_batch_f64, .-asm_rrf_score_batch_f64

    .p2align 4

/* void asm_rank_fuse_batch_f64(const double *base, const double *authority,
 *                              const double *bonus, const double *decay,
 *                              size_t n, double *out)
 * x0 = base, x1 = authority, x2 = bonus, x3 = decay, x4 = n, x5 = out.
 * out[i] = (base[i] * authority[i] + bonus[i]) * decay[i]; safe on n = 0.
 * Only caller-saved registers are touched. */
    .globl asm_rank_fuse_batch_f64
    .type asm_rank_fuse_batch_f64, @function
asm_rank_fuse_batch_f64:
    cmp     x4, #2
    b.lo    .Lrf_scalar_check
.Lrf_loop2:
    ldr     q2, [x2], #16
    ldr     q3, [x0], #16
    ldr     q4, [x1], #16
    fmla    v2.2d, v3.2d, v4.2d
    ldr     q6, [x3], #16
    fmul    v2.2d, v2.2d, v6.2d
    str     q2, [x5], #16
    subs    x4, x4, #2
    cmp     x4, #2
    b.hs    .Lrf_loop2
.Lrf_scalar_check:
    cbz     x4, .Lrf_done
.Lrf_scalar:
    ldr     d2, [x2], #8
    ldr     d3, [x0], #8
    ldr     d4, [x1], #8
    fmadd   d2, d3, d4, d2
    ldr     d6, [x3], #8
    fmul    d2, d2, d6
    str     d2, [x5], #8
    subs    x4, x4, #1
    b.ne    .Lrf_scalar
.Lrf_done:
    ret
    .size asm_rank_fuse_batch_f64, .-asm_rank_fuse_batch_f64

    .p2align 4

/* void asm_ascii_lower(const uint8_t *src, uint8_t *dst, size_t len)
 * x0 = src, x1 = dst, x2 = len. 16 bytes per iteration with an unsigned
 * range mask for 'A'..='Z', plus a scalar tail. Safe on len = 0. */
    .globl asm_ascii_lower
    .type asm_ascii_lower, @function
asm_ascii_lower:
    movi    v2.16b, #65
    movi    v3.16b, #90
    movi    v4.16b, #32
    cmp     x2, #16
    b.lo    .Llower_tail_check
.Llower_loop16:
    ldr     q0, [x0], #16
    cmhs    v1.16b, v0.16b, v2.16b
    cmls    v5.16b, v0.16b, v3.16b
    and     v1.16b, v1.16b, v5.16b
    and     v1.16b, v1.16b, v4.16b
    orr     v0.16b, v0.16b, v1.16b
    str     q0, [x1], #16
    subs    x2, x2, #16
    cmp     x2, #16
    b.hs    .Llower_loop16
.Llower_tail_check:
    cbz     x2, .Llower_done
.Llower_byte:
    ldrb    w6, [x0], #1
    sub     w7, w6, #65
    cmp     w7, #25
    b.hi    .Llower_keep
    orr     w6, w6, #32
.Llower_keep:
    strb    w6, [x1], #1
    subs    x2, x2, #1
    b.ne    .Llower_byte
.Llower_done:
    ret
    .size asm_ascii_lower, .-asm_ascii_lower

    .p2align 4

/* uint32_t asm_simhash_hamming_256(const uint64_t a[4], const uint64_t b[4])
 * x0 = a, x1 = b, return w0 in 0..256. Two 16-byte xors fold all four u64
 * lanes; NEON popcount plus a pairwise long-add ladder reduces it. */
    .globl asm_simhash_hamming_256
    .type asm_simhash_hamming_256, @function
asm_simhash_hamming_256:
    ldr     q0, [x0]
    ldr     q1, [x0, #16]
    ldr     q2, [x1]
    ldr     q3, [x1, #16]
    eor     v0.16b, v0.16b, v2.16b
    eor     v1.16b, v1.16b, v3.16b
    cnt     v0.16b, v0.16b
    cnt     v1.16b, v1.16b
    add     v0.16b, v0.16b, v1.16b
    uaddlp  v0.8h, v0.16b
    uaddlp  v0.4s, v0.8h
    uaddlp  v0.2d, v0.4s
    addp    d0, v0.2d
    fmov    x0, d0
    ret
    .size asm_simhash_hamming_256, .-asm_simhash_hamming_256

    .p2align 4

/* uint64_t asm_crc32c_hash64(const uint8_t *data, size_t len)
 * x0 = data, x1 = len, return x0. Hardware CRC32C over three interleaved
 * accumulators (24 bytes per iteration), 8-byte steps, then a 1-byte tail.
 * len = 0 never dereferences data. Only caller-saved registers are
 * touched. The finalizer matches the x86_64 kernel bit-for-bit so hashes
 * stay identical across architectures: each lane is mixed non-linearly
 * (multiply + rotate) before folding so lane swaps cannot collide. */
    .globl asm_crc32c_hash64
    .type asm_crc32c_hash64, @function
asm_crc32c_hash64:
    mov     x9, x1
    movz    x4, #0x7c15
    movk    x4, #0x7f4a, lsl #16
    movk    x4, #0x779b, lsl #32
    movk    x4, #0x9e37, lsl #48
    movz    x5, #0xeb4f
    movk    x5, #0x27d4, lsl #16
    movk    x5, #0xae3d, lsl #32
    movk    x5, #0xc2b2, lsl #48
    movz    x6, #0x79f9
    movk    x6, #0x9e37, lsl #16
    movk    x6, #0x67b1, lsl #32
    movk    x6, #0x1656, lsl #48
    add     x4, x4, x9
    add     x5, x5, x9
    add     x6, x6, x9
    cbz     x1, .Lcrc_final
    cmp     x1, #24
    b.lo    .Lcrc_q
.Lcrc_loop24:
    ldr     x10, [x0], #8
    ldr     x11, [x0], #8
    ldr     x12, [x0], #8
    crc32cx w4, w4, x10
    crc32cx w5, w5, x11
    crc32cx w6, w6, x12
    subs    x1, x1, #24
    cmp     x1, #24
    b.hs    .Lcrc_loop24
.Lcrc_q:
    cmp     x1, #8
    b.lo    .Lcrc_b
.Lcrc_loop8:
    ldr     x10, [x0], #8
    crc32cx w4, w4, x10
    subs    x1, x1, #8
    cmp     x1, #8
    b.hs    .Lcrc_loop8
.Lcrc_b:
    cbz     x1, .Lcrc_final
.Lcrc_loop1:
    ldrb    w10, [x0], #1
    crc32cb w4, w4, w10
    subs    x1, x1, #1
    b.ne    .Lcrc_loop1
.Lcrc_final:
    movz    x7, #0xca87
    movk    x7, #0x85eb, lsl #16
    movk    x7, #0x779b, lsl #32
    movk    x7, #0x9e37, lsl #48
    mul     x5, x5, x7
    ror     x5, x5, #43
    movz    x7, #0xeb4f
    movk    x7, #0x27d4, lsl #16
    movk    x7, #0xae3d, lsl #32
    movk    x7, #0xc2b2, lsl #48
    mul     x6, x6, x7
    ror     x6, x6, #21
    mov     x0, x4
    eor     x0, x0, x5
    add     x0, x0, x6
    eor     x0, x0, x9
    lsr     x7, x0, #33
    eor     x0, x0, x7
    movz    x7, #0x8ccd
    movk    x7, #0xed55, lsl #16
    movk    x7, #0xafd7, lsl #32
    movk    x7, #0xff51, lsl #48
    mul     x0, x0, x7
    lsr     x7, x0, #29
    eor     x0, x0, x7
    movz    x7, #0xec53
    movk    x7, #0x1a85, lsl #16
    movk    x7, #0xb9fe, lsl #32
    movk    x7, #0xc4ce, lsl #48
    mul     x0, x0, x7
    lsr     x7, x0, #32
    eor     x0, x0, x7
    ret
    .size asm_crc32c_hash64, .-asm_crc32c_hash64

    .section .note.GNU-stack,"",@progbits
