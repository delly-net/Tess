# Tess runtime — Linux x86-64 platform shim (v0.5 M21D).
#
# Provides the runtime state block, the anonymous mmap/munmap primitives used
# by runtime/core/mem.tess, raw read/write/exit system calls for
# runtime/core/{io,panic}.tess, and the panic state/frame storage.
# Written in the AT&T subset understood by the self-hosted assembler
# (`movq`/`movl`/`xorl`/`syscall`, RIP-relative `leaq`).
#
# The allocator keeps its address-sorted free list head in the first quad of
# `tess_rt_state_area`; the remaining quads are reserved for later runtime
# state. The panic state lives in a separate area so a panic can be reported
# even while the allocator is mid-operation.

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

# Panic state: source file, line, column, JSON flag, frame count.
tess_panic_state_area:
	.quad 0
	.quad 0
	.quad 0
	.quad 0
	.quad 0

# Up to 64 Tess-level frames: name pointer and line, stored separately.
tess_panic_frame_names:
	.zero 512
tess_panic_frame_lines:
	.zero 512

# One-byte scratch used by the panic reporter's byte-wise writers.
tess_panic_scratch:
	.zero 8

	.text
	.globl tess_rt_state
	.type tess_rt_state, @function
tess_rt_state:
	leaq tess_rt_state_area(%rip), %rax
	ret

	.globl tess_rt_panic_state
	.type tess_rt_panic_state, @function
tess_rt_panic_state:
	leaq tess_panic_state_area(%rip), %rax
	ret

	.globl tess_rt_frame_names
	.type tess_rt_frame_names, @function
tess_rt_frame_names:
	leaq tess_panic_frame_names(%rip), %rax
	ret

	.globl tess_rt_frame_lines
	.type tess_rt_frame_lines, @function
tess_rt_frame_lines:
	leaq tess_panic_frame_lines(%rip), %rax
	ret

	.globl tess_rt_scratch
	.type tess_rt_scratch, @function
tess_rt_scratch:
	leaq tess_panic_scratch(%rip), %rax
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

# tess_rt_write(fd, buffer, length) -> bytes written, or a negative errno.
	.globl tess_rt_write
	.type tess_rt_write, @function
tess_rt_write:
	movl $1, %eax
	syscall
	ret

# tess_rt_read(fd, buffer, length) -> bytes read (0 at EOF), or negative errno.
	.globl tess_rt_read
	.type tess_rt_read, @function
tess_rt_read:
	xorl %eax, %eax
	syscall
	ret

# tess_rt_exit(code) -> never returns.
	.globl tess_rt_exit
	.type tess_rt_exit, @function
tess_rt_exit:
	movl $231, %eax
	syscall
	ud2
