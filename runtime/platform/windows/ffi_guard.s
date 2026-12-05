# Tess runtime — Windows x86-64 FFI boundary guard (v0.5 M22Q).
#
# Provides the symbols the generated C ABI wrappers call:
#
#   tess_ffi_jmp_buffer()   -> address of the guard buffer
#   tess_ffi_guard_arm()    -> mark the guard active and install the thunk
#   tess_ffi_guard_disarm() -> clear the guard
#
# Unlike the Linux member, this one is CRT-free: Windows programs on the
# self-hosted toolchain do not link MSVCRT, so `setjmp`/`longjmp` are
# implemented here over the Win64 nonvolatile integer registers (rbx, rbp,
# rdi, rsi, r12-r15) plus the saved stack and instruction pointers. The
# backend only allocates xmm0-xmm3, so callee-saved xmm6-xmm15 are never
# written by generated code and are not part of the snapshot (declared
# boundary in the v0.5 plan).
#
# This file is archived as a separate member (`ffi_guard.obj`): pure Tess
# executables never reference the three arm/disarm symbols, so they do not
# pull it. Link units that do (cdylib wrappers) get the guard and the
# longjmp thunk.
#
# The buffer lives in `shim.obj`'s `tess_ffi_state_area` at offset 24. Layout
# inside the 256-byte buffer:
#   0 rbx, 8 rbp, 16 rdi, 24 rsi, 32 caller-rsp, 40 return-rip,
#   48 r12, 56 r13, 64 r14, 72 r15.

	.text

# tess_ffi_jmp_buffer() -> state+24 (the buffer used by the caller's setjmp).
	.globl tess_ffi_jmp_buffer
tess_ffi_jmp_buffer:
	leaq tess_ffi_state_area(%rip), %rax
	addq $24, %rax
	ret

# tess_ffi_guard_arm(): active=1, hook=longjmp thunk.
	.globl tess_ffi_guard_arm
tess_ffi_guard_arm:
	leaq tess_ffi_state_area(%rip), %rax
	movl $1, %edx
	movq %rdx, 8(%rax)
	leaq tess_ffi_guard_longjmp_thunk(%rip), %rcx
	movq %rcx, 16(%rax)
	ret

# tess_ffi_guard_disarm(): active=0, hook=0.
	.globl tess_ffi_guard_disarm
tess_ffi_guard_disarm:
	leaq tess_ffi_state_area(%rip), %rax
	xorl %edx, %edx
	movq %rdx, 8(%rax)
	movq %rdx, 16(%rax)
	ret

# setjmp(rcx = buffer) -> 0 on the initial return, 1 after longjmp.
	.globl setjmp
setjmp:
	movq %rbx, 0(%rcx)
	movq %rbp, 8(%rcx)
	movq %rdi, 16(%rcx)
	movq %rsi, 24(%rcx)
	movq %r12, 48(%rcx)
	movq %r13, 56(%rcx)
	movq %r14, 64(%rcx)
	movq %r15, 72(%rcx)
	leaq 8(%rsp), %rax
	movq %rax, 32(%rcx)
	movq (%rsp), %rax
	movq %rax, 40(%rcx)
	xorl %eax, %eax
	ret

# longjmp(rcx = buffer, edx = value): restore the snapshot and resume after
# the matching setjmp call. A zero value is normalized to 1 so callers can
# distinguish the jump from the initial return.
	.globl longjmp
longjmp:
	movq 0(%rcx), %rbx
	movq 8(%rcx), %rbp
	movq 16(%rcx), %rdi
	movq 24(%rcx), %rsi
	movq 48(%rcx), %r12
	movq 56(%rcx), %r13
	movq 64(%rcx), %r14
	movq 72(%rcx), %r15
	movl %edx, %eax
	testl %eax, %eax
	jne .Ltess_longjmp_go
	movl $1, %eax
.Ltess_longjmp_go:
	movq 32(%rcx), %r10
	movq 40(%rcx), %r11
	subq $8, %r10
	movq %r11, (%r10)
	movq %r10, %rsp
	ret

# longjmp thunk installed by arm(); called indirectly from shim.obj's
# tess_rt_ffi_guard_jump after panic.tess has recorded the error.
tess_ffi_guard_longjmp_thunk:
	subq $40, %rsp
	leaq tess_ffi_state_area(%rip), %rcx
	addq $24, %rcx
	movl $1, %edx
	call longjmp
	ud2
