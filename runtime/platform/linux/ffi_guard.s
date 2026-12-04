# Tess runtime — Linux x86-64 FFI boundary guard (v0.5 M21H).
#
# Provides the symbols the generated C ABI wrappers already call:
#
#   tess_ffi_jmp_buffer()  -> address of a jmp_buf-sized buffer
#   tess_ffi_guard_arm()   -> mark the guard active and install the thunk
#   tess_ffi_guard_disarm() -> clear the guard
#
# The longjmp thunk is the only part that references libc (`longjmp`). This
# file is archived as a separate member (`ffi_guard.o`): programs that never
# reference the three symbols above (pure Tess executables) do not pull it, so
# they stay libc-free. Link units that do pull it (cdylib/plugin wrappers)
# already link libc and use its `setjmp` on the same buffer.
#
# The buffer lives in `shim.o`'s `tess_ffi_state_area` at offset 24; the first
# two quads stay the M21G error pointer and guard flag. glibc's jmp_buf is 200
# bytes on x86-64, and the state area reserves 256 bytes from offset 24.

	.text

# tess_ffi_jmp_buffer() -> state+24 (the buffer used by the caller's setjmp).
	.globl tess_ffi_jmp_buffer
	.type tess_ffi_jmp_buffer, @function
tess_ffi_jmp_buffer:
	leaq tess_ffi_state_area(%rip), %rax
	addq $24, %rax
	ret

# tess_ffi_guard_arm(): active=1, hook=longjmp thunk.
	.globl tess_ffi_guard_arm
	.type tess_ffi_guard_arm, @function
tess_ffi_guard_arm:
	leaq tess_ffi_state_area(%rip), %rax
	movl $1, %edx
	movq %rdx, 8(%rax)
	leaq tess_ffi_guard_longjmp_thunk(%rip), %rcx
	movq %rcx, 16(%rax)
	ret

# tess_ffi_guard_disarm(): active=0, hook=0.
	.globl tess_ffi_guard_disarm
	.type tess_ffi_guard_disarm, @function
tess_ffi_guard_disarm:
	leaq tess_ffi_state_area(%rip), %rax
	xorl %edx, %edx
	movq %rdx, 8(%rax)
	movq %rdx, 16(%rax)
	ret

# longjmp thunk installed by arm(); called indirectly from shim.o's
# tess_rt_ffi_guard_jump after panic.tess has recorded the error.
	.type tess_ffi_guard_longjmp_thunk, @function
tess_ffi_guard_longjmp_thunk:
	subq $8, %rsp
	leaq tess_ffi_state_area(%rip), %rdi
	addq $24, %rdi
	movl $1, %esi
	call longjmp
	ud2
