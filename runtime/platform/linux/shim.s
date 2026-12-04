# Tess runtime — Linux x86-64 platform shim (v0.5 M21B).
#
# Provides the runtime state block and the anonymous mmap/munmap primitives
# used by runtime/core/mem.tess. Written in the AT&T subset understood by the
# self-hosted assembler (`movq`/`movl`/`xorq`/`syscall`, RIP-relative `leaq`).
#
# The allocator keeps its address-sorted free list head in the first quad of
# `tess_rt_state_area`; the remaining quads are reserved for later runtime
# state (arrays, panic frames, …).
#
# mmap/munmap use raw Linux x86-64 system calls so the runtime needs no libc.

	.data
	.p2align 3
tess_rt_state_area:
	.quad 0
	.quad 0
	.quad 0
	.quad 0
	.quad 0
	.quad 0
	.quad 0
	.quad 0

	.text
	.globl tess_rt_state
	.type tess_rt_state, @function
tess_rt_state:
	leaq tess_rt_state_area(%rip), %rax
	ret

# tess_rt_mmap(size) -> address, or a negative errno on failure.
# mmap(NULL, size, PROT_READ|PROT_WRITE, MAP_PRIVATE|MAP_ANONYMOUS, -1, 0)
	.globl tess_rt_mmap
	.type tess_rt_mmap, @function
tess_rt_mmap:
	movq %rdi, %rsi
	xorq %rdi, %rdi
	movl $3, %edx
	movq $34, %r10
	movq $-1, %r8
	xorq %r9, %r9
	movl $9, %eax
	syscall
	ret

# tess_rt_munmap(address, size) -> 0, or a negative errno on failure.
	.globl tess_rt_munmap
	.type tess_rt_munmap, @function
tess_rt_munmap:
	movl $11, %eax
	syscall
	ret

# The allocator's checked arithmetic refers to the runtime panic helpers. M21B
# does not port panic yet, so these fail closed with an illegal instruction
# instead of silently continuing with a corrupted result.
	.globl tess_panic_overflow
	.type tess_panic_overflow, @function
tess_panic_overflow:
	ud2

	.globl tess_panic_div_zero
	.type tess_panic_div_zero, @function
tess_panic_div_zero:
	ud2
