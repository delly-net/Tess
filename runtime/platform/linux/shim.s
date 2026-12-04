# Tess runtime — Linux x86-64 platform shim (v0.5 M21A).
#
# Provides the runtime state block and the fixed 64 KiB arena used by
# runtime/core/mem.tess. Written in the AT&T subset understood by the
# self-hosted assembler (`.zero`, `.section`, RIP-relative `leaq`).
#
# M21A does not use OS allocation yet; mmap/munmap and the system-call layer
# are M21 follow-up work.

	.data
	.p2align 3
tess_rt_state_area:
	.quad 0
	.quad 0

	.section .bss
	.p2align 4
tess_rt_arena_area:
	.zero 65536

	.text
	.globl tess_rt_state
	.type tess_rt_state, @function
tess_rt_state:
	leaq tess_rt_state_area(%rip), %rax
	ret

	.globl tess_rt_arena
	.type tess_rt_arena, @function
tess_rt_arena:
	leaq tess_rt_arena_area(%rip), %rax
	ret

	.globl tess_rt_arena_len
	.type tess_rt_arena_len, @function
tess_rt_arena_len:
	movq $65536, %rax
	ret

# The allocator's checked arithmetic refers to the runtime panic helpers. M21A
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
