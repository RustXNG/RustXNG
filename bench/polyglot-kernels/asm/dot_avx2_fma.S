    .text
    .p2align 5

// float asm_dot_f32_avx2_fma(const float *a, const float *b, size_t n)
// System V AMD64 ABI: rdi = a, rsi = b, rdx = n, return xmm0.
    .globl asm_dot_f32_avx2_fma
    .type asm_dot_f32_avx2_fma, @function
asm_dot_f32_avx2_fma:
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
    vaddps  %ymm1, %ymm0, %ymm0
    vaddps  %ymm3, %ymm2, %ymm2
    vaddps  %ymm2, %ymm0, %ymm0

    cmpq    $8, %rdx
    jb      .Ldot_reduce

.Ldot_loop8:
    vmovups     (%rdi), %ymm4
    vfmadd231ps (%rsi), %ymm4, %ymm0
    addq    $32, %rdi
    addq    $32, %rsi
    subq    $8, %rdx
    cmpq    $8, %rdx
    jae     .Ldot_loop8

.Ldot_reduce:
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
    vfmadd231ss (%rsi), %xmm1, %xmm0
    addq    $4, %rdi
    addq    $4, %rsi
    decq    %rdx
    jnz     .Ldot_tail

.Ldot_done:
    ret
    .size asm_dot_f32_avx2_fma, .-asm_dot_f32_avx2_fma

    .p2align 5

// float asm_norm2_f32_avx2_fma(const float *a, size_t n)
// System V AMD64 ABI: rdi = a, rsi = n, return xmm0.
    .globl asm_norm2_f32_avx2_fma
    .type asm_norm2_f32_avx2_fma, @function
asm_norm2_f32_avx2_fma:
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
    vaddps  %ymm1, %ymm0, %ymm0
    vaddps  %ymm3, %ymm2, %ymm2
    vaddps  %ymm2, %ymm0, %ymm0

    cmpq    $8, %rsi
    jb      .Lnorm_reduce

.Lnorm_loop8:
    vmovups     (%rdi), %ymm4
    vfmadd231ps %ymm4, %ymm4, %ymm0
    addq    $32, %rdi
    subq    $8, %rsi
    cmpq    $8, %rsi
    jae     .Lnorm_loop8

.Lnorm_reduce:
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
    vfmadd231ss %xmm1, %xmm1, %xmm0
    addq    $4, %rdi
    decq    %rsi
    jnz     .Lnorm_tail

.Lnorm_done:
    ret
    .size asm_norm2_f32_avx2_fma, .-asm_norm2_f32_avx2_fma

    .section .note.GNU-stack,"",@progbits
