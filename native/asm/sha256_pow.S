    .section .rodata
    .p2align 6
.Lsha_k:
    .long 0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5
    .long 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5
    .long 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3
    .long 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174
    .long 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc
    .long 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da
    .long 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7
    .long 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967
    .long 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13
    .long 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85
    .long 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3
    .long 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070
    .long 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5
    .long 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3
    .long 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208
    .long 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2
.Lsha_swap:
    .byte 3,2,1,0, 7,6,5,4, 11,10,9,8, 15,14,13,12

    .text
    /* Once W[t..t+3] is in xmm0, reuse its slot for W[t+16..t+19]. */
    .macro rounds t, w0, w1, w2, w3
    movdqa  .Lsha_k+4*(\t)(%rip), %xmm0
    paddd   \w0, %xmm0
    .if \t < 48
    sha256msg1 \w1, \w0
    movdqa  \w3, %xmm7
    palignr $4, \w2, %xmm7
    .endif
    sha256rnds2 %xmm0, %xmm1, %xmm2
    pshufd  $0x0e, %xmm0, %xmm0
    .if \t < 48
    paddd   %xmm7, \w0
    sha256msg2 \w3, \w0
    .endif
    sha256rnds2 %xmm0, %xmm2, %xmm1
    .endm

    .p2align 5
    .globl asm_sha256_block_shani
    .type asm_sha256_block_shani, @function
asm_sha256_block_shani:
    /* SHA256RNDS2 expects ABEF and CDGH from high to low dword. */
    movdqu  (%rdi), %xmm0
    movdqu  16(%rdi), %xmm1
    movdqa  %xmm1, %xmm2
    shufps  $0x11, %xmm0, %xmm1
    shufps  $0xbb, %xmm0, %xmm2
    movdqa  %xmm1, %xmm8
    movdqa  %xmm2, %xmm9

    movdqa  .Lsha_swap(%rip), %xmm7
    movdqu  (%rsi), %xmm3
    movdqu  16(%rsi), %xmm4
    movdqu  32(%rsi), %xmm5
    movdqu  48(%rsi), %xmm6
    pshufb  %xmm7, %xmm3
    pshufb  %xmm7, %xmm4
    pshufb  %xmm7, %xmm5
    pshufb  %xmm7, %xmm6

    .irp base, 0, 16, 32, 48
    rounds \base,    %xmm3, %xmm4, %xmm5, %xmm6
    rounds \base+4,  %xmm4, %xmm5, %xmm6, %xmm3
    rounds \base+8,  %xmm5, %xmm6, %xmm3, %xmm4
    rounds \base+12, %xmm6, %xmm3, %xmm4, %xmm5
    .endr

    paddd   %xmm8, %xmm1
    paddd   %xmm9, %xmm2
    movdqa  %xmm1, %xmm0
    shufps  $0xbb, %xmm2, %xmm0
    shufps  $0x11, %xmm2, %xmm1
    movdqu  %xmm0, (%rdi)
    movdqu  %xmm1, 16(%rdi)
    ret
    .size asm_sha256_block_shani, .-asm_sha256_block_shani

    /* One SHA-NI compression of block, midstate pre-packed in xmm10/xmm11. */
    .macro pow_compress
    movdqu  (%rbx), %xmm3
    movdqu  16(%rbx), %xmm4
    movdqu  32(%rbx), %xmm5
    movdqu  48(%rbx), %xmm6
    pshufb  %xmm12, %xmm3
    pshufb  %xmm12, %xmm4
    pshufb  %xmm12, %xmm5
    pshufb  %xmm12, %xmm6
    movdqa  %xmm10, %xmm1
    movdqa  %xmm11, %xmm2
    .irp base, 0, 16, 32, 48
    rounds \base,    %xmm3, %xmm4, %xmm5, %xmm6
    rounds \base+4,  %xmm4, %xmm5, %xmm6, %xmm3
    rounds \base+8,  %xmm5, %xmm6, %xmm3, %xmm4
    rounds \base+12, %xmm6, %xmm3, %xmm4, %xmm5
    .endr
    paddd   %xmm10, %xmm1
    paddd   %xmm11, %xmm2
    .endm

    /* Advance the in-block decimal digits; stop at digit-length rollover. */
    .macro pow_advance loop_label
    movq    %r13, %rax
.Lpow_inc_\@:
    cmpb    $57, -1(%rbx,%rax)
    jne     .Lpow_bump_\@
    movb    $48, -1(%rbx,%rax)
    decq    %rax
    cmpq    %r12, %rax
    ja      .Lpow_inc_\@
    jmp     .Lpow_exhausted
.Lpow_bump_\@:
    incb    -1(%rbx,%rax)
    decq    %r14
    jnz     \loop_label
    jmp     .Lpow_exhausted
    .endm

    .p2align 5
    .globl asm_sha256_pow_scan_shani
    .type asm_sha256_pow_scan_shani, @function
/* int asm_sha256_pow_scan_shani(const uint32_t midstate[8],
 *                              uint8_t block[64], size_t digit_start,
 *                              size_t digit_end_idx, uint32_t difficulty,
 *                              uint64_t max_iters, uint64_t *out_iter,
 *                              uint32_t out_state[8])
 * Scans max_iters single-block SHA-256 digests. block holds the fully
 * padded final block with the current decimal nonce digits at
 * [digit_start, digit_end_idx); digits are incremented in place between
 * hashes. The caller must slice ranges so every increment stays within
 * the fixed digit width. difficulty 1..64 selects the required leading
 * hex zeros. Returns 1 and fills out_iter/out_state on a hit, else 0. */
asm_sha256_pow_scan_shani:
    testq   %r9, %r9
    jz      .Lpow_zero
    cmpq    %rcx, %rdx
    jae     .Lpow_zero
    /* digit_end_idx > 64 would index past block[64]; reject cleanly. */
    cmpq    $64, %rcx
    ja      .Lpow_zero
    cmpl    $64, %r8d
    ja      .Lpow_zero
    pushq   %rbx
    pushq   %r12
    pushq   %r13
    pushq   %r14
    pushq   %r15
    movq    %rsi, %rbx
    movq    %rdx, %r12
    movq    %rcx, %r13
    movq    %r9, %r14
    movq    %r9, %r15
    /* Pack midstate once: xmm10 = ABEF, xmm11 = CDGH (high dword = A, C). */
    movdqu  (%rdi), %xmm0
    movdqu  16(%rdi), %xmm1
    movdqa  %xmm1, %xmm2
    shufps  $0x11, %xmm0, %xmm1
    shufps  $0xbb, %xmm0, %xmm2
    movdqa  %xmm1, %xmm10
    movdqa  %xmm2, %xmm11
    movdqa  .Lsha_swap(%rip), %xmm12
    cmpl    $8, %r8d
    ja      .Lpow_setup_deep
    /* d <= 8: one pextrd + test on lane A rejects nearly every hash. */
    xorl    %r11d, %r11d
    testl   %r8d, %r8d
    jz      .Lpow_loop_d8
    movl    $-1, %eax
    movl    %r8d, %ecx
    shll    $2, %ecx
    negl    %ecx
    shll    %cl, %eax
    movl    %eax, %r11d
.Lpow_loop_d8:
    pow_compress
    pextrd  $3, %xmm1, %eax
    testl   %r11d, %eax
    jz      .Lpow_hit
    pow_advance .Lpow_loop_d8
.Lpow_setup_deep:
    /* d > 8: r10 = full 64-bit words to zero, cl = partial-word shift.
       pow_compress and pow_advance never touch GPRs, so cl stays live. */
    movl    %r8d, %r10d
    andl    $15, %r10d
    shll    $2, %r10d
    movl    $64, %ecx
    subl    %r10d, %ecx
    andl    $63, %ecx
    movl    %r8d, %r10d
    shrl    $4, %r10d
.Lpow_loop_deep:
    pow_compress
    testl   %r10d, %r10d
    jz      .Lpow_deep_k0
    pextrq  $1, %xmm1, %rax
    testq   %rax, %rax
    jnz     .Lpow_deep_miss
    cmpq    $1, %r10
    jbe     .Lpow_deep_p1
    pextrq  $1, %xmm2, %rdx
    testq   %rdx, %rdx
    jnz     .Lpow_deep_miss
    cmpq    $2, %r10
    jbe     .Lpow_deep_p2
    pextrq  $0, %xmm1, %r8
    testq   %r8, %r8
    jnz     .Lpow_deep_miss
    cmpq    $3, %r10
    jbe     .Lpow_deep_p3
    pextrq  $0, %xmm2, %r9
    testq   %r9, %r9
    jz      .Lpow_hit
    jmp     .Lpow_deep_miss
.Lpow_deep_k0:
    pextrq  $1, %xmm1, %rax
    shrq    %cl, %rax
    jz      .Lpow_hit
    jmp     .Lpow_deep_miss
.Lpow_deep_p1:
    testl   %ecx, %ecx
    jz      .Lpow_hit
    pextrq  $1, %xmm2, %rdx
    shrq    %cl, %rdx
    jz      .Lpow_hit
    jmp     .Lpow_deep_miss
.Lpow_deep_p2:
    testl   %ecx, %ecx
    jz      .Lpow_hit
    pextrq  $0, %xmm1, %r8
    shrq    %cl, %r8
    jz      .Lpow_hit
    jmp     .Lpow_deep_miss
.Lpow_deep_p3:
    testl   %ecx, %ecx
    jz      .Lpow_hit
    pextrq  $0, %xmm2, %r9
    shrq    %cl, %r9
    jz      .Lpow_hit
.Lpow_deep_miss:
    pow_advance .Lpow_loop_deep
.Lpow_hit:
    /* Unpack (F,E,B,A)/(H,G,D,C) into state words A..H. */
    movdqa  %xmm1, %xmm0
    shufps  $0xbb, %xmm2, %xmm0
    shufps  $0x11, %xmm2, %xmm1
    movq    48(%rsp), %rdx          /* out_iter */
    movq    56(%rsp), %rcx          /* out_state */
    movups  %xmm0, (%rcx)
    movups  %xmm1, 16(%rcx)
    movq    %r15, %rax
    subq    %r14, %rax
    movq    %rax, (%rdx)
    movl    $1, %eax
.Lpow_epilogue:
    popq    %r15
    popq    %r14
    popq    %r13
    popq    %r12
    popq    %rbx
    ret
.Lpow_exhausted:
    xorl    %eax, %eax
    jmp     .Lpow_epilogue
.Lpow_zero:
    xorl    %eax, %eax
    ret
    .size asm_sha256_pow_scan_shani, .-asm_sha256_pow_scan_shani

    .section .note.GNU-stack,"",@progbits
