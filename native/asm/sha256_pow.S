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

    .section .note.GNU-stack,"",@progbits
