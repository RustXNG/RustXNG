    .section .rodata
.Lshift:    .byte 63
.Llimit:    .byte -102
.Lspace:    .byte 32
.Llt:       .byte 60
.Lgt:       .byte 62
.Lamp:      .byte 38
.Lquote:    .byte 34
.Lapos:     .byte 39

    .text
    .macro lower_constants
    vpbroadcastb .Lshift(%rip), %ymm2
    vpbroadcastb .Llimit(%rip), %ymm3
    vpbroadcastb .Lspace(%rip), %ymm4
    .endm

    .macro lower_chunk
    /* Shift A..Z to -128..-103 for a single signed comparison. */
    vpaddb  %ymm2, %ymm0, %ymm1
    vpcmpgtb %ymm1, %ymm3, %ymm1
    vpand   %ymm4, %ymm1, %ymm1
    vpor    %ymm1, %ymm0, %ymm0
    .endm

    .p2align 5
    .globl asm_ascii_lower
    .type asm_ascii_lower, @function
asm_ascii_lower:
    cmpq    $32, %rdx
    jb      .Llower_tail
    lower_constants
    cmpq    $64, %rdx
    jb      .Llower_chunk32
.Llower_loop64:
    vmovdqu (%rdi), %ymm0
    lower_chunk
    vmovdqu %ymm0, (%rsi)
    vmovdqu 32(%rdi), %ymm0
    lower_chunk
    vmovdqu %ymm0, 32(%rsi)
    addq    $64, %rdi
    addq    $64, %rsi
    subq    $64, %rdx
    cmpq    $64, %rdx
    jae     .Llower_loop64
.Llower_chunk32:
    cmpq    $32, %rdx
    jb      .Llower_tail
    vmovdqu (%rdi), %ymm0
    lower_chunk
    vmovdqu %ymm0, (%rsi)
    addq    $32, %rdi
    addq    $32, %rsi
    subq    $32, %rdx
.Llower_tail:
    testq   %rdx, %rdx
    jz      .Llower_done
.Llower_byte:
    movzbl  (%rdi), %eax
    leal    -65(%rax), %ecx
    leal    32(%rax), %r8d
    cmpl    $26, %ecx
    cmovb   %r8d, %eax
    movb    %al, (%rsi)
    incq    %rdi
    incq    %rsi
    decq    %rdx
    jnz     .Llower_byte
.Llower_done:
    vzeroupper
    ret
    .size asm_ascii_lower, .-asm_ascii_lower

    .p2align 5
    .globl asm_collapse_ws
    .type asm_collapse_ws, @function
asm_collapse_ws:
    xorl    %eax, %eax
    xorl    %r8d, %r8d
    vpbroadcastb .Lspace(%rip), %ymm2
.Lws_loop:
    cmpq    $32, %rsi
    jb      .Lws_tail
    vmovdqu (%rdi), %ymm0
    vpminub %ymm2, %ymm0, %ymm1
    vpcmpeqb %ymm0, %ymm1, %ymm1
    vpmovmskb %ymm1, %ecx
    testl   %ecx, %ecx
    jnz     .Lws_check_spaces
.Lws_ready:
    testl   %r8d, %r8d
    jz      .Lws_copy
    movb    $32, (%rdx,%rax)
    incq    %rax
    xorl    %r8d, %r8d
.Lws_copy:
    vmovdqu %ymm0, (%rdx,%rax)
    addq    $32, %rax
    addq    $32, %rdi
    subq    $32, %rsi
    jmp     .Lws_loop
.Lws_check_spaces:
    /* Already-normalized text can include isolated spaces across chunks. */
    leal    (%rcx,%rcx), %r9d
    testl   %ecx, %r9d
    jnz     .Lws_mixed
    vpcmpeqb %ymm2, %ymm0, %ymm1
    vpmovmskb %ymm1, %r9d
    cmpl    %ecx, %r9d
    jne     .Lws_mixed
    testb   $1, %cl
    jz      .Lws_check_end
    testq   %rax, %rax
    jz      .Lws_mixed
    testl   %r8d, %r8d
    jnz     .Lws_mixed
.Lws_check_end:
    testl   %ecx, %ecx
    jns     .Lws_ready
    cmpq    $32, %rsi
    je      .Lws_mixed
    cmpb    $32, 32(%rdi)
    ja      .Lws_ready
.Lws_mixed:
    movl    $32, %ecx
    jmp     .Lws_bytes
.Lws_tail:
    testq   %rsi, %rsi
    jz      .Lws_done
    movl    %esi, %ecx
.Lws_bytes:
    subq    %rcx, %rsi
.Lws_byte:
    movzbl  (%rdi), %r9d
    incq    %rdi
    cmpb    $32, %r9b
    ja      .Lws_print
    je      .Lws_space
    subl    $9, %r9d
    cmpl    $4, %r9d
    ja      .Lws_next
.Lws_space:
    /* Defer a separator until another printable byte follows. */
    testq   %rax, %rax
    setne   %r8b
    jmp     .Lws_next
.Lws_print:
    testl   %r8d, %r8d
    jz      .Lws_store
    movb    $32, (%rdx,%rax)
    incq    %rax
    xorl    %r8d, %r8d
.Lws_store:
    movb    %r9b, (%rdx,%rax)
    incq    %rax
.Lws_next:
    decl    %ecx
    jnz     .Lws_byte
    jmp     .Lws_loop
.Lws_done:
    vzeroupper
    ret
    .size asm_collapse_ws, .-asm_collapse_ws

    .p2align 5
    .globl asm_html_scan_structural
    .type asm_html_scan_structural, @function
asm_html_scan_structural:
    movq    %rsi, %rax
    cmpq    %rsi, %rdx
    jae     .Lscan_done
    subq    %rdx, %rsi
    cmpq    $32, %rsi
    jb      .Lscan_tail
    vpbroadcastb .Llt(%rip), %ymm3
    vpbroadcastb .Lgt(%rip), %ymm4
    vpbroadcastb .Lamp(%rip), %ymm5
    vpbroadcastb .Lquote(%rip), %ymm6
    vpbroadcastb .Lapos(%rip), %ymm7
    cmpq    $64, %rsi
    jb      .Lscan_loop
.Lscan_loop64:
    /* Two 32B chunks share one movmskb branch per 64 bytes. */
    vmovdqu (%rdi,%rdx), %ymm0
    vpcmpeqb %ymm3, %ymm0, %ymm1
    vpcmpeqb %ymm4, %ymm0, %ymm2
    vpor    %ymm2, %ymm1, %ymm10
    vpcmpeqb %ymm5, %ymm0, %ymm1
    vpcmpeqb %ymm6, %ymm0, %ymm2
    vpor    %ymm2, %ymm1, %ymm1
    vpcmpeqb %ymm7, %ymm0, %ymm0
    vpor    %ymm0, %ymm1, %ymm1
    vpor    %ymm1, %ymm10, %ymm10
    vmovdqu 32(%rdi,%rdx), %ymm0
    vpcmpeqb %ymm3, %ymm0, %ymm1
    vpcmpeqb %ymm4, %ymm0, %ymm2
    vpor    %ymm2, %ymm1, %ymm11
    vpcmpeqb %ymm5, %ymm0, %ymm1
    vpcmpeqb %ymm6, %ymm0, %ymm2
    vpor    %ymm2, %ymm1, %ymm1
    vpcmpeqb %ymm7, %ymm0, %ymm0
    vpor    %ymm0, %ymm1, %ymm1
    vpor    %ymm1, %ymm11, %ymm11
    vpor    %ymm11, %ymm10, %ymm1
    vpmovmskb %ymm1, %ecx
    testl   %ecx, %ecx
    jnz     .Lscan_hit64
    addq    $64, %rdx
    subq    $64, %rsi
    cmpq    $64, %rsi
    jae     .Lscan_loop64
.Lscan_loop:
    cmpq    $32, %rsi
    jb      .Lscan_tail
    vmovdqu (%rdi,%rdx), %ymm0
    vpcmpeqb %ymm3, %ymm0, %ymm1
    vpcmpeqb %ymm4, %ymm0, %ymm2
    vpor    %ymm2, %ymm1, %ymm1
    vpcmpeqb %ymm5, %ymm0, %ymm2
    vpcmpeqb %ymm6, %ymm0, %ymm8
    vpor    %ymm8, %ymm2, %ymm2
    vpcmpeqb %ymm7, %ymm0, %ymm0
    vpor    %ymm2, %ymm1, %ymm1
    vpor    %ymm0, %ymm1, %ymm1
    vpmovmskb %ymm1, %ecx
    testl   %ecx, %ecx
    jnz     .Lscan_match
    addq    $32, %rdx
    subq    $32, %rsi
    cmpq    $32, %rsi
    jae     .Lscan_loop
.Lscan_tail:
    cmpq    %rax, %rdx
    je      .Lscan_done
    movabsq $((1<<60)|(1<<62)|(1<<38)|(1<<34)|(1<<39)), %r8
.Lscan_byte:
    movzbl  (%rdi,%rdx), %ecx
    cmpl    $63, %ecx
    ja      .Lscan_next
    btq     %rcx, %r8
    jc      .Lscan_found
.Lscan_next:
    incq    %rdx
    cmpq    %rax, %rdx
    jb      .Lscan_byte
    jmp     .Lscan_done
.Lscan_hit64:
    vpmovmskb %ymm10, %ecx
    testl   %ecx, %ecx
    jnz     .Lscan_match
    vpmovmskb %ymm11, %ecx
    addq    $32, %rdx
    tzcntl  %ecx, %ecx
    addq    %rcx, %rdx
    jmp     .Lscan_found
.Lscan_match:
    tzcntl  %ecx, %ecx
    addq    %rcx, %rdx
.Lscan_found:
    movq    %rdx, %rax
.Lscan_done:
    vzeroupper
    ret
    .size asm_html_scan_structural, .-asm_html_scan_structural

    .p2align 5
    .globl asm_memmem_ci
    .type asm_memmem_ci, @function
asm_memmem_ci:
    xorl    %eax, %eax
    testq   %rcx, %rcx
    jz      .Lfind_done
    subq    %rcx, %rsi
    jb      .Lfind_miss
    /* Count valid starts so every candidate has a complete suffix. */
    incq    %rsi
    xorl    %r8d, %r8d
    cmpq    $32, %rsi
    jb      .Lfind_tail
    cmpq    $2, %rcx
    jb      .Lfind_single
    /* Dual-byte filter: require needle[0] and needle[n-1] to match. */
    lower_constants
    vpbroadcastb (%rdx), %ymm5
    movzbl  -1(%rdx,%rcx), %eax
    vmovd   %eax, %xmm6
    vpbroadcastb %xmm6, %ymm6
.Lfind_dual_loop:
    /* Both 32B windows stay in bounds while n - start >= 32. */
    leaq    -1(%rdi,%rcx), %r11
    vmovdqu (%rdi,%r8), %ymm0
    lower_chunk
    vpcmpeqb %ymm5, %ymm0, %ymm0
    vpmovmskb %ymm0, %r9d
    vmovdqu (%r11,%r8), %ymm0
    lower_chunk
    vpcmpeqb %ymm6, %ymm0, %ymm0
    vpmovmskb %ymm0, %r10d
    andl    %r9d, %r10d
    testl   %r10d, %r10d
    jz      .Lfind_dual_next
.Lfind_dual_cand:
    tzcntl  %r10d, %eax
    blsr    %r10d, %r10d
    addq    %r8, %rax
    leaq    (%rdi,%rax), %r11
    movl    $1, %r9d
.Lfind_dual_verify:
    movzbl  (%r11,%r9), %eax
    subb    $65, %al
    cmpb    $26, %al
    jae     .Lfind_dual_cmp
    addb    $32, %al
.Lfind_dual_cmp:
    addb    $65, %al
    cmpb    (%rdx,%r9), %al
    jne     .Lfind_dual_reject
    incq    %r9
    cmpq    %rcx, %r9
    jb      .Lfind_dual_verify
    subq    %rdi, %r11
    movq    %r11, %rax
    jmp     .Lfind_done
.Lfind_dual_reject:
    testl   %r10d, %r10d
    jnz     .Lfind_dual_cand
.Lfind_dual_next:
    addq    $32, %r8
    movq    %rsi, %rax
    subq    %r8, %rax
    cmpq    $32, %rax
    jae     .Lfind_dual_loop
    movq    %rax, %rsi
    jmp     .Lfind_tail
.Lfind_single:
    lower_constants
    vpbroadcastb (%rdx), %ymm5
.Lfind_loop:
    vmovdqu (%rdi,%r8), %ymm0
    lower_chunk
    vpcmpeqb %ymm5, %ymm0, %ymm0
    vpmovmskb %ymm0, %r9d
    testl   %r9d, %r9d
    jz      .Lfind_next
.Lfind_candidate:
    tzcntl  %r9d, %r11d
    addq    %r8, %r11
    movl    $1, %r10d
    jmp     .Lfind_check
.Lfind_next:
    addq    $32, %r8
    subq    $32, %rsi
    cmpq    $32, %rsi
    jae     .Lfind_loop
.Lfind_tail:
    testq   %rsi, %rsi
    jz      .Lfind_miss
    xorl    %r9d, %r9d
.Lfind_start:
    movq    %r8, %r11
    xorl    %r10d, %r10d
.Lfind_check:
    addq    %rdi, %r11
    cmpq    %rcx, %r10
    je      .Lfind_found
.Lfind_verify:
    movzbl  (%r11,%r10), %eax
    subb    $65, %al
    cmpb    $26, %al
    jae     .Lfind_compare
    addb    $32, %al
.Lfind_compare:
    addb    $65, %al
    cmpb    (%rdx,%r10), %al
    jne     .Lfind_reject
    incq    %r10
    cmpq    %rcx, %r10
    jb      .Lfind_verify
.Lfind_found:
    subq    %rdi, %r11
    movq    %r11, %rax
    jmp     .Lfind_done
.Lfind_reject:
    testl   %r9d, %r9d
    jz      .Lfind_advance
    leal    -1(%r9), %eax
    andl    %eax, %r9d
    jnz     .Lfind_candidate
    jmp     .Lfind_next
.Lfind_advance:
    incq    %r8
    decq    %rsi
    jnz     .Lfind_start
.Lfind_miss:
    movq    $-1, %rax
.Lfind_done:
    vzeroupper
    ret
    .size asm_memmem_ci, .-asm_memmem_ci

    .p2align 5
    .globl asm_url_hash64
    .type asm_url_hash64, @function
asm_url_hash64:
    movq    %rsi, %r9
    movabsq $0xa0761d6478bd642f, %rax
    movabsq $0xe7037ed1a0b428db, %r8
    cmpq    $16, %rsi
    jb      .Lhash_tail
.Lhash_loop:
    xorq    (%rdi), %rax
    movq    8(%rdi), %rcx
    xorq    %r8, %rcx
    mulq    %rcx
    xorq    %rdx, %rax
    addq    $16, %rdi
    subq    $16, %rsi
    cmpq    $16, %rsi
    jae     .Lhash_loop
.Lhash_tail:
    /* Overlapping endpoint loads stay inside the final partial block. */
    cmpq    $8, %rsi
    jb      .Lhash_small
    xorq    (%rdi), %rax
    xorq    -8(%rdi,%rsi), %r8
    jmp     .Lhash_mix
.Lhash_small:
    cmpq    $4, %rsi
    jb      .Lhash_short
    movl    (%rdi), %ecx
    movl    -4(%rdi,%rsi), %edx
    xorq    %rcx, %rax
    xorq    %rdx, %r8
    jmp     .Lhash_mix
.Lhash_short:
    testq   %rsi, %rsi
    jz      .Lhash_mix
    movzbl  (%rdi), %ecx
    movzbl  -1(%rdi,%rsi), %edx
    shrq    $1, %rsi
    shll    $8, %ecx
    movb    (%rdi,%rsi), %cl
    xorq    %rcx, %rax
    xorq    %rdx, %r8
.Lhash_mix:
    mulq    %r8
    xorq    %rdx, %rax
    movabsq $0x8ebc6af09c88c6e3, %r8
    xorq    %r9, %r8
    mulq    %r8
    xorq    %rdx, %rax
    ret
    .size asm_url_hash64, .-asm_url_hash64

    .p2align 5
/* uint64_t asm_crc32c_hash64(const uint8_t *data, size_t len)
 * rdi = data, rsi = len, return rax. SSE4.2 hardware CRC32C over three
 * interleaved accumulators (48 and 24 bytes per iteration; qword i always
 * folds into lane i mod 3). len = 0 never dereferences data. Only
 * caller-saved registers are touched. */
    .globl asm_crc32c_hash64
    .type asm_crc32c_hash64, @function
asm_crc32c_hash64:
    movq    %rsi, %r9
    movabsq $0x9e3779b97f4a7c15, %rax
    movabsq $0xc2b2ae3d27d4eb4f, %rcx
    movabsq $0x165667b19e3779f9, %r8
    addq    %r9, %rax
    addq    %r9, %rcx
    addq    %r9, %r8
    testq   %rsi, %rsi
    jz      .Lcrc_final
    cmpq    $48, %rsi
    jb      .Lcrc_lt48
.Lcrc_loop48:
    /* Six independent crc32q chains keep both crc pipes busy. */
    crc32q  (%rdi), %rax
    crc32q  8(%rdi), %rcx
    crc32q  16(%rdi), %r8
    crc32q  24(%rdi), %rax
    crc32q  32(%rdi), %rcx
    crc32q  40(%rdi), %r8
    addq    $48, %rdi
    subq    $48, %rsi
    cmpq    $48, %rsi
    jae     .Lcrc_loop48
.Lcrc_lt48:
    cmpq    $24, %rsi
    jb      .Lcrc_q
.Lcrc_loop24:
    crc32q  (%rdi), %rax
    crc32q  8(%rdi), %rcx
    crc32q  16(%rdi), %r8
    addq    $24, %rdi
    subq    $24, %rsi
    cmpq    $24, %rsi
    jae     .Lcrc_loop24
.Lcrc_q:
    cmpq    $8, %rsi
    jb      .Lcrc_b
.Lcrc_loop8:
    crc32q  (%rdi), %rax
    addq    $8, %rdi
    subq    $8, %rsi
    cmpq    $8, %rsi
    jae     .Lcrc_loop8
.Lcrc_b:
    testq   %rsi, %rsi
    jz      .Lcrc_final
.Lcrc_loop1:
    crc32b  (%rdi), %eax
    incq    %rdi
    decq    %rsi
    jnz     .Lcrc_loop1
.Lcrc_final:
    /* Mix each lane non-linearly before folding so lane swaps cannot collide. */
    movabsq $0x9e3779b185ebca87, %rdx
    imulq   %rdx, %rcx
    rolq    $21, %rcx
    movabsq $0xc2b2ae3d27d4eb4f, %rdx
    imulq   %rdx, %r8
    rolq    $43, %r8
    xorq    %rcx, %rax
    addq    %r8, %rax
    xorq    %r9, %rax
    movq    %rax, %r9
    shrq    $33, %r9
    xorq    %r9, %rax
    movabsq $0xff51afd7ed558ccd, %r9
    imulq   %r9, %rax
    movq    %rax, %r9
    shrq    $29, %r9
    xorq    %r9, %rax
    movabsq $0xc4ceb9fe1a85ec53, %r9
    imulq   %r9, %rax
    movq    %rax, %r9
    shrq    $32, %r9
    xorq    %r9, %rax
    ret
    .size asm_crc32c_hash64, .-asm_crc32c_hash64

    .p2align 5
/* uint32_t asm_simhash_hamming_256(const uint64_t a[4], const uint64_t b[4])
 * rdi = a, rsi = b, return eax in 0..256. SSE4.2 POPCNT, four independent
 * xor/popcnt chains. Only caller-saved registers are touched. */
    .globl asm_simhash_hamming_256
    .type asm_simhash_hamming_256, @function
asm_simhash_hamming_256:
    movq    (%rdi), %rax
    xorq    (%rsi), %rax
    popcntq %rax, %rax
    movq    8(%rdi), %rcx
    xorq    8(%rsi), %rcx
    popcntq %rcx, %rcx
    movq    16(%rdi), %rdx
    xorq    16(%rsi), %rdx
    popcntq %rdx, %rdx
    movq    24(%rdi), %r8
    xorq    24(%rsi), %r8
    popcntq %r8, %r8
    addq    %rcx, %rax
    addq    %r8, %rdx
    addq    %rdx, %rax
    ret
    .size asm_simhash_hamming_256, .-asm_simhash_hamming_256

    .section .note.GNU-stack,"",@progbits
