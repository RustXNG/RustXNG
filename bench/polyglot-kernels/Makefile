CC    := clang
RUSTC := rustc

.PHONY: all bench clean

all: build/polyglot_bench

build:
	mkdir -p build

build/c_kernels.o: c/dot_norm.c | build
	$(CC) -O3 -mavx2 -mfma -Wall -Wextra -c $< -o $@

build/asm_kernels.o: asm/dot_avx2_fma.S | build
	$(CC) -O3 -c $< -o $@

build/polyglot_bench: rust_bench.rs build/c_kernels.o build/asm_kernels.o
	env -u LD_LIBRARY_PATH -u LD_PRELOAD $(RUSTC) --edition=2024 -O -C opt-level=3 rust_bench.rs \
		-C link-arg=build/c_kernels.o \
		-C link-arg=build/asm_kernels.o \
		-C link-arg=-lm -C link-arg=-lpthread -C link-arg=-ldl \
		-o $@

bench: build/polyglot_bench
	taskset -c 0 ./build/polyglot_bench

clean:
	rm -rf build
