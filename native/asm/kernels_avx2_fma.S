/* x86_64 AVX2+FMA kernels for the optional `native-kernels` feature.
 * System V AMD64 ABI. Accumulation order matches the Rust dot_avx2_fma
 * kernel bit-for-bit: four 8-lane accumulators per 32-element block, the
 * 8-lane loop feeds the first accumulator before combining, and the scalar
 * tail multiplies and adds separately (no tail FMA). */

    .text
    .p2align 5

/* float asm_dot_f32(const float *a, const float *b, size_t n)
 * rdi = a, rsi = b, rdx = n, return xmm0. Safe on n = 0. */
    .globl asm_dot_f32
    .type asm_dot_f32, @function
asm_dot_f32:
    vxorps  %ymm0, %ymm0, %ymm0
    vxorps  %ymm1, %ymm1, %ymm1
    vxorps  %ymm2, %ymm2, %ymm2
    vxorps  %ymm3, %ymm3, %ymm3

    cmpq    $32, %rdx
    jb      .Ldot_vec8

.Ldot_loop32:
    vmovups     (%rdi), %ymm4
    vfmadd231ps (%rsi), %ymm4, %ymm0
    vmovups     32(%rdi), %ymm5
    vfmadd231ps 32(%rsi), %ymm5, %ymm1
    vmovups     64(%rdi), %ymm6
    vfmadd231ps 64(%rsi), %ymm6, %ymm2
    vmovups     96(%rdi), %ymm7
    vfmadd231ps 96(%rsi), %ymm7, %ymm3

    addq    $128, %rdi
    addq    $128, %rsi
    subq    $32, %rdx
    cmpq    $32, %rdx
    jae     .Ldot_loop32

.Ldot_vec8:
    cmpq    $8, %rdx
    jb      .Ldot_combine

.Ldot_loop8:
    vmovups     (%rdi), %ymm4
    vfmadd231ps (%rsi), %ymm4, %ymm0
    addq    $32, %rdi
    addq    $32, %rsi
    subq    $8, %rdx
    cmpq    $8, %rdx
    jae     .Ldot_loop8

.Ldot_combine:
    vaddps  %ymm1, %ymm0, %ymm0
    vaddps  %ymm3, %ymm2, %ymm2
    vaddps  %ymm2, %ymm0, %ymm0

    vextractf128 $1, %ymm0, %xmm1
    vaddps  %xmm1, %xmm0, %xmm0
    vmovhlps %xmm0, %xmm0, %xmm1
    vaddps  %xmm1, %xmm0, %xmm0
    vshufps $1, %xmm0, %xmm0, %xmm1
    vaddss  %xmm1, %xmm0, %xmm0
    vzeroupper

    testq   %rdx, %rdx
    jz      .Ldot_done

.Ldot_tail:
    vmovss      (%rdi), %xmm1
    vmulss      (%rsi), %xmm1, %xmm1
    vaddss      %xmm1, %xmm0, %xmm0
    addq    $4, %rdi
    addq    $4, %rsi
    decq    %rdx
    jnz     .Ldot_tail

.Ldot_done:
    ret
    .size asm_dot_f32, .-asm_dot_f32

/* Advances rdi by r11 bytes, reads the query from r10, returns eax.
 * The scalar tail also clobbers ecx and edx. */
    .macro dot_i8_row
    vpxor   %ymm0, %ymm0, %ymm0
    vpxor   %ymm1, %ymm1, %ymm1
    cmpq    $32, %r11
    jb      2f
1:
    vpmovsxbw (%rdi), %ymm2
    vpmovsxbw (%r10), %ymm3
    vpmaddwd %ymm3, %ymm2, %ymm2
    vpaddd  %ymm2, %ymm0, %ymm0
    vpmovsxbw 16(%rdi), %ymm2
    vpmovsxbw 16(%r10), %ymm3
    vpmaddwd %ymm3, %ymm2, %ymm2
    vpaddd  %ymm2, %ymm1, %ymm1
    addq    $32, %rdi
    addq    $32, %r10
    subq    $32, %r11
    cmpq    $32, %r11
    jae     1b
2:
    cmpq    $16, %r11
    jb      3f
    vpmovsxbw (%rdi), %ymm2
    vpmovsxbw (%r10), %ymm3
    vpmaddwd %ymm3, %ymm2, %ymm2
    vpaddd  %ymm2, %ymm0, %ymm0
    addq    $16, %rdi
    addq    $16, %r10
    subq    $16, %r11
3:
    vpaddd  %ymm1, %ymm0, %ymm0
    vextracti128 $1, %ymm0, %xmm1
    vpaddd  %xmm1, %xmm0, %xmm0
    vpsrldq $8, %xmm0, %xmm1
    vpaddd  %xmm1, %xmm0, %xmm0
    vpsrldq $4, %xmm0, %xmm1
    vpaddd  %xmm1, %xmm0, %xmm0
    vmovd   %xmm0, %eax
    vzeroupper
    testq   %r11, %r11
    jz      5f
4:
    movsbl  (%rdi), %ecx
    movsbl  (%r10), %edx
    imull   %edx, %ecx
    addl    %ecx, %eax
    incq    %rdi
    incq    %r10
    decq    %r11
    jnz     4b
5:
    .endm

    .p2align 5
    .globl asm_dot_i8
    .type asm_dot_i8, @function
asm_dot_i8:
    movq    %rsi, %r10
    movq    %rdx, %r11
    dot_i8_row
    ret
    .size asm_dot_i8, .-asm_dot_i8

    .p2align 5
    .globl asm_dot_batch_i8
    .type asm_dot_batch_i8, @function
asm_dot_batch_i8:
    testq   %r8, %r8
    jz      .Li8_done
    /* Preserve the query, dimension and scale across the row tail. */
    vmovq   %rdx, %xmm4
    vmovq   %rcx, %xmm5
    vmovaps %xmm0, %xmm7
.Li8_row:
    vmovq   %xmm4, %r10
    vmovq   %xmm5, %r11
    dot_i8_row
    vcvtsi2ssl %eax, %xmm0, %xmm0
    vmulss  (%rsi), %xmm7, %xmm1
    vmulss  %xmm1, %xmm0, %xmm0
    vmovss  %xmm0, (%r9)
    addq    $4, %rsi
    addq    $4, %r9
    decq    %r8
    jnz     .Li8_row
.Li8_done:
    ret
    .size asm_dot_batch_i8, .-asm_dot_batch_i8

    .p2align 5

/* float asm_norm2_f32(const float *a, size_t n)
 * rdi = a, rsi = n, return xmm0. Safe on n = 0. */
    .globl asm_norm2_f32
    .type asm_norm2_f32, @function
asm_norm2_f32:
    vxorps  %ymm0, %ymm0, %ymm0
    vxorps  %ymm1, %ymm1, %ymm1
    vxorps  %ymm2, %ymm2, %ymm2
    vxorps  %ymm3, %ymm3, %ymm3

    cmpq    $32, %rsi
    jb      .Lnorm_vec8

.Lnorm_loop32:
    vmovups     (%rdi), %ymm4
    vfmadd231ps %ymm4, %ymm4, %ymm0
    vmovups     32(%rdi), %ymm5
    vfmadd231ps %ymm5, %ymm5, %ymm1
    vmovups     64(%rdi), %ymm6
    vfmadd231ps %ymm6, %ymm6, %ymm2
    vmovups     96(%rdi), %ymm7
    vfmadd231ps %ymm7, %ymm7, %ymm3

    addq    $128, %rdi
    subq    $32, %rsi
    cmpq    $32, %rsi
    jae     .Lnorm_loop32

.Lnorm_vec8:
    cmpq    $8, %rsi
    jb      .Lnorm_combine

.Lnorm_loop8:
    vmovups     (%rdi), %ymm4
    vfmadd231ps %ymm4, %ymm4, %ymm0
    addq    $32, %rdi
    subq    $8, %rsi
    cmpq    $8, %rsi
    jae     .Lnorm_loop8

.Lnorm_combine:
    vaddps  %ymm1, %ymm0, %ymm0
    vaddps  %ymm3, %ymm2, %ymm2
    vaddps  %ymm2, %ymm0, %ymm0

    vextractf128 $1, %ymm0, %xmm1
    vaddps  %xmm1, %xmm0, %xmm0
    vmovhlps %xmm0, %xmm0, %xmm1
    vaddps  %xmm1, %xmm0, %xmm0
    vshufps $1, %xmm0, %xmm0, %xmm1
    vaddss  %xmm1, %xmm0, %xmm0
    vzeroupper

    testq   %rsi, %rsi
    jz      .Lnorm_done

.Lnorm_tail:
    vmovss      (%rdi), %xmm1
    vmulss      %xmm1, %xmm1, %xmm1
    vaddss      %xmm1, %xmm0, %xmm0
    addq    $4, %rdi
    decq    %rsi
    jnz     .Lnorm_tail

.Lnorm_done:
    ret
    .size asm_norm2_f32, .-asm_norm2_f32

    .p2align 5

/* void asm_dot_batch_f32(const float *store, const float *query,
 *                        size_t dim, size_t count, float *out)
 * rdi = store, rsi = query, rdx = dim, rcx = count, r8 = out.
 * Computes out[r] = dot(store + r * dim, query, dim); safe on dim = 0
 * and count = 0. Only caller-saved registers are touched. */
    .globl asm_dot_batch_f32
    .type asm_dot_batch_f32, @function
asm_dot_batch_f32:
    testq   %rcx, %rcx
    jz      .Lbatch_done

.Lbatch_row:
    movq    %rsi, %r11
    movq    %rdx, %r10
    vxorps  %ymm0, %ymm0, %ymm0
    vxorps  %ymm1, %ymm1, %ymm1
    vxorps  %ymm2, %ymm2, %ymm2
    vxorps  %ymm3, %ymm3, %ymm3

    cmpq    $32, %r10
    jb      .Lbatch_vec8

.Lbatch_loop32:
    vmovups     (%rdi), %ymm4
    vfmadd231ps (%r11), %ymm4, %ymm0
    vmovups     32(%rdi), %ymm5
    vfmadd231ps 32(%r11), %ymm5, %ymm1
    vmovups     64(%rdi), %ymm6
    vfmadd231ps 64(%r11), %ymm6, %ymm2
    vmovups     96(%rdi), %ymm7
    vfmadd231ps 96(%r11), %ymm7, %ymm3

    addq    $128, %rdi
    addq    $128, %r11
    subq    $32, %r10
    cmpq    $32, %r10
    jae     .Lbatch_loop32

.Lbatch_vec8:
    cmpq    $8, %r10
    jb      .Lbatch_combine

.Lbatch_loop8:
    vmovups     (%rdi), %ymm4
    vfmadd231ps (%r11), %ymm4, %ymm0
    addq    $32, %rdi
    addq    $32, %r11
    subq    $8, %r10
    cmpq    $8, %r10
    jae     .Lbatch_loop8

.Lbatch_combine:
    vaddps  %ymm1, %ymm0, %ymm0
    vaddps  %ymm3, %ymm2, %ymm2
    vaddps  %ymm2, %ymm0, %ymm0

    vextractf128 $1, %ymm0, %xmm1
    vaddps  %xmm1, %xmm0, %xmm0
    vmovhlps %xmm0, %xmm0, %xmm1
    vaddps  %xmm1, %xmm0, %xmm0
    vshufps $1, %xmm0, %xmm0, %xmm1
    vaddss  %xmm1, %xmm0, %xmm0
    vzeroupper

    testq   %r10, %r10
    jz      .Lbatch_store

.Lbatch_tail:
    vmovss      (%rdi), %xmm1
    vmulss      (%r11), %xmm1, %xmm1
    vaddss      %xmm1, %xmm0, %xmm0
    addq    $4, %rdi
    addq    $4, %r11
    decq    %r10
    jnz     .Lbatch_tail

.Lbatch_store:
    vmovss  %xmm0, (%r8)
    addq    $4, %r8
    decq    %rcx
    jnz     .Lbatch_row

.Lbatch_done:
    ret
    .size asm_dot_batch_f32, .-asm_dot_batch_f32

    .p2align 5
    .globl asm_rrf_score_batch_f64
    .type asm_rrf_score_batch_f64, @function
asm_rrf_score_batch_f64:
    xorl    %eax, %eax
    cmpq    $4, %rcx
    jb      .Lrrf_tail
    vbroadcastsd %xmm0, %ymm0
    vbroadcastsd .Lrrf_bias(%rip), %ymm3
    vpcmpeqd %xmm4, %xmm4, %xmm4
    vpslld  $31, %xmm4, %xmm4
    movq    %rcx, %r9
    andq    $-8, %r9
    testq   %r9, %r9
    jz      .Lrrf_vec4
.Lrrf_loop8:
    /* Two independent divide chains overlap in the FP divider. */
    vpxor   (%rdi,%rax,4), %xmm4, %xmm1
    vcvtdq2pd %xmm1, %ymm1
    vaddpd  %ymm3, %ymm1, %ymm1
    vaddpd  %ymm1, %ymm0, %ymm1
    vmovupd (%rsi,%rax,8), %ymm2
    vdivpd  %ymm1, %ymm2, %ymm2
    vpxor   16(%rdi,%rax,4), %xmm4, %xmm5
    vcvtdq2pd %xmm5, %ymm5
    vaddpd  %ymm3, %ymm5, %ymm5
    vaddpd  %ymm5, %ymm0, %ymm5
    vmovupd 32(%rsi,%rax,8), %ymm6
    vdivpd  %ymm5, %ymm6, %ymm6
    vmulpd  (%rdx,%rax,8), %ymm2, %ymm2
    vmovupd %ymm2, (%r8,%rax,8)
    vmulpd  32(%rdx,%rax,8), %ymm6, %ymm6
    vmovupd %ymm6, 32(%r8,%rax,8)
    addq    $8, %rax
    cmpq    %r9, %rax
    jb      .Lrrf_loop8
.Lrrf_vec4:
    movq    %rcx, %r9
    andq    $-4, %r9
    cmpq    %r9, %rax
    jae     .Lrrf_tail
.Lrrf_loop:
    /* Undo the signed conversion bias exactly before adding a fractional k. */
    vpxor   (%rdi,%rax,4), %xmm4, %xmm1
    vcvtdq2pd %xmm1, %ymm1
    vaddpd  %ymm3, %ymm1, %ymm1
    vaddpd  %ymm1, %ymm0, %ymm1
    vmovupd (%rsi,%rax,8), %ymm2
    vdivpd  %ymm1, %ymm2, %ymm2
    vmulpd  (%rdx,%rax,8), %ymm2, %ymm2
    vmovupd %ymm2, (%r8,%rax,8)
    addq    $4, %rax
    cmpq    %r9, %rax
    jb      .Lrrf_loop
.Lrrf_tail:
    cmpq    %rcx, %rax
    je      .Lrrf_done
.Lrrf_scalar:
    movl    (%rdi,%rax,4), %r9d
    vcvtsi2sdq %r9, %xmm0, %xmm1
    vaddsd  %xmm1, %xmm0, %xmm1
    vmovsd  (%rsi,%rax,8), %xmm2
    vdivsd  %xmm1, %xmm2, %xmm2
    vmulsd  (%rdx,%rax,8), %xmm2, %xmm2
    vmovsd  %xmm2, (%r8,%rax,8)
    incq    %rax
    cmpq    %rcx, %rax
    jb      .Lrrf_scalar
.Lrrf_done:
    vzeroupper
    ret
    .size asm_rrf_score_batch_f64, .-asm_rrf_score_batch_f64

    .p2align 5
/* void asm_rank_fuse_batch_f64(const double *base, const double *authority,
 *                              const double *bonus, const double *decay,
 *                              size_t n, double *out)
 * rdi = base, rsi = authority, rdx = bonus, rcx = decay, r8 = n, r9 = out.
 * out[i] = (base[i] * authority[i] + bonus[i]) * decay[i]; safe on n = 0.
 * Only caller-saved registers are touched. */
    .globl asm_rank_fuse_batch_f64
    .type asm_rank_fuse_batch_f64, @function
asm_rank_fuse_batch_f64:
    xorl    %eax, %eax
    cmpq    $8, %r8
    jb      .Lrf_vec4
.Lrf_loop8:
    vmovupd     (%rsi,%rax,8), %ymm0
    vmovupd     (%rdx,%rax,8), %ymm1
    vfmadd231pd (%rdi,%rax,8), %ymm0, %ymm1
    vmulpd      (%rcx,%rax,8), %ymm1, %ymm1
    vmovupd     %ymm1, (%r9,%rax,8)
    vmovupd     32(%rsi,%rax,8), %ymm0
    vmovupd     32(%rdx,%rax,8), %ymm1
    vfmadd231pd 32(%rdi,%rax,8), %ymm0, %ymm1
    vmulpd      32(%rcx,%rax,8), %ymm1, %ymm1
    vmovupd     %ymm1, 32(%r9,%rax,8)
    addq    $8, %rax
    leaq    -8(%r8), %r10
    cmpq    %r10, %rax
    jbe     .Lrf_loop8
.Lrf_vec4:
    movq    %r8, %r10
    subq    %rax, %r10
    cmpq    $4, %r10
    jb      .Lrf_tail
    vmovupd     (%rsi,%rax,8), %ymm0
    vmovupd     (%rdx,%rax,8), %ymm1
    vfmadd231pd (%rdi,%rax,8), %ymm0, %ymm1
    vmulpd      (%rcx,%rax,8), %ymm1, %ymm1
    vmovupd     %ymm1, (%r9,%rax,8)
    addq    $4, %rax
.Lrf_tail:
    cmpq    %r8, %rax
    je      .Lrf_done
.Lrf_scalar:
    vmovsd      (%rsi,%rax,8), %xmm0
    vmovsd      (%rdx,%rax,8), %xmm1
    vfmadd231sd (%rdi,%rax,8), %xmm0, %xmm1
    vmulsd      (%rcx,%rax,8), %xmm1, %xmm1
    vmovsd      %xmm1, (%r9,%rax,8)
    incq    %rax
    cmpq    %r8, %rax
    jb      .Lrf_scalar
.Lrf_done:
    vzeroupper
    ret
    .size asm_rank_fuse_batch_f64, .-asm_rank_fuse_batch_f64

    .section .rodata
    .p2align 3
.Lrrf_bias:
    .double 2147483648.0

    .section .note.GNU-stack,"",@progbits
