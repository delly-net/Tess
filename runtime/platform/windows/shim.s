# Tess runtime — Windows x86-64 platform shim (v0.5 M22M).
#
# Provides the runtime state block, the VirtualAlloc/VirtualFree primitives used
# by runtime/core/mem.tess, raw console/std file I/O through kernel32, process
# exit, the panic state/frame storage and the CLI state. Written in the AT&T
# subset understood by the self-hosted assembler and follows the Win64 calling
# convention: integer arguments in rcx/rdx/r8/r9, 32 bytes of shadow space
# before every call, 16-byte stack alignment at each `call`.
#
# The functions are deliberately not marked `.type X, @function`: the COFF
# writer would emit `.pdata` unwind records for the `push rbp; mov rbp,rsp;
# sub rsp,N` shape, which these hand-written leaf helpers do not follow.
#
# Scope (M22M): allocator state, console/file-descriptor I/O for fds 0/1/2,
# exit, command-line state and the FFI state block. Filesystem, process and
# plugin primitives are not provided on Windows yet; programs that reference
# them fail closed at link time.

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

# CLI state: argc, argv and envp captured by `tess_set_args`.
tess_cli_state_area:
	.quad 0
	.quad 0
	.quad 0

# `tess_last_error` storage (512 bytes, mirrors runtime.c's static buffer).
tess_error_area:
	.zero 512

# FFI boundary state: recorded error TessStr pointer, guard flag, longjmp hook
# and a jmp_buf-sized buffer. The layout matches the Linux shim so ffi.tess
# offsets stay unchanged; the guard is never armed on Windows in M22M.
	.globl tess_ffi_state_area
tess_ffi_state_area:
	.quad 0
	.quad 0
	.quad 0
	.zero 256

# Returned when no error has been recorded yet.
tess_error_default_text:
	.byte 117, 110, 107, 110, 111, 119, 110, 32, 101, 114, 114, 111, 114, 0

	.text
	.globl tess_rt_state
tess_rt_state:
	leaq tess_rt_state_area(%rip), %rax
	ret

	.globl tess_rt_panic_state
tess_rt_panic_state:
	leaq tess_panic_state_area(%rip), %rax
	ret

	.globl tess_rt_frame_names
tess_rt_frame_names:
	leaq tess_panic_frame_names(%rip), %rax
	ret

	.globl tess_rt_frame_lines
tess_rt_frame_lines:
	leaq tess_panic_frame_lines(%rip), %rax
	ret

	.globl tess_rt_scratch
tess_rt_scratch:
	leaq tess_panic_scratch(%rip), %rax
	ret

# tess_rt_mmap(size) -> address, or -1 on failure.
# VirtualAlloc(NULL, size, MEM_COMMIT|MEM_RESERVE, PAGE_READWRITE)
	.globl tess_rt_mmap
tess_rt_mmap:
	subq $40, %rsp
	movq %rcx, %rdx
	xorq %rcx, %rcx
	movq $12288, %r8
	movq $4, %r9
	call VirtualAlloc
	testq %rax, %rax
	jne .Ltess_mmap_ok
	movq $-1, %rax
.Ltess_mmap_ok:
	addq $40, %rsp
	ret

# tess_rt_munmap(address, size) -> 0, or -1 on failure.
# VirtualFree(address, 0, MEM_RELEASE)
	.globl tess_rt_munmap
tess_rt_munmap:
	subq $40, %rsp
	xorl %edx, %edx
	movq $32768, %r8
	call VirtualFree
	testl %eax, %eax
	je .Ltess_munmap_fail
	xorl %eax, %eax
	jmp .Ltess_munmap_done
.Ltess_munmap_fail:
	movq $-1, %rax
.Ltess_munmap_done:
	addq $40, %rsp
	ret

# tess_rt_write(fd, buffer, length) -> bytes written, or -1.
# fds 1 and 2 map to STD_OUTPUT_HANDLE (-11) and STD_ERROR_HANDLE (-12).
	.globl tess_rt_write
tess_rt_write:
	subq $72, %rsp
	movq %rdx, 48(%rsp)
	movq %r8, 56(%rsp)
	cmpq $1, %rcx
	je .Ltess_write_out
	cmpq $2, %rcx
	je .Ltess_write_err
	movq $-1, %rax
	addq $72, %rsp
	ret
.Ltess_write_out:
	movq $-11, %rcx
	jmp .Ltess_write_get
.Ltess_write_err:
	movq $-12, %rcx
.Ltess_write_get:
	call GetStdHandle
	movq %rax, %rcx
	movq 48(%rsp), %rdx
	movq 56(%rsp), %r8
	leaq 64(%rsp), %r9
	movq $0, 32(%rsp)
	call WriteFile
	testl %eax, %eax
	je .Ltess_write_fail
	movq 64(%rsp), %rax
	addq $72, %rsp
	ret
.Ltess_write_fail:
	movq $-1, %rax
	addq $72, %rsp
	ret

# tess_rt_read(fd, buffer, length) -> bytes read (0 at EOF), or -1.
# Only fd 0 (STD_INPUT_HANDLE, -10) is supported.
	.globl tess_rt_read
tess_rt_read:
	subq $72, %rsp
	cmpq $0, %rcx
	jne .Ltess_read_fail
	movq %rdx, 48(%rsp)
	movq %r8, 56(%rsp)
	movq $-10, %rcx
	call GetStdHandle
	movq %rax, %rcx
	movq 48(%rsp), %rdx
	movq 56(%rsp), %r8
	leaq 64(%rsp), %r9
	movq $0, 32(%rsp)
	call ReadFile
	testl %eax, %eax
	je .Ltess_read_fail
	movq 64(%rsp), %rax
	addq $72, %rsp
	ret
.Ltess_read_fail:
	movq $-1, %rax
	addq $72, %rsp
	ret

# tess_rt_exit(code) -> never returns.
	.globl tess_rt_exit
tess_rt_exit:
	subq $40, %rsp
	call ExitProcess
	ud2

# tess_set_args(argc, argv) -> Unit
# Windows has no envp array available here, so `tess_cli_env` reports every
# variable as unset (a documented M22M boundary).
	.globl tess_set_args
tess_set_args:
	leaq tess_cli_state_area(%rip), %rax
	movq %rcx, (%rax)
	movq %rdx, 8(%rax)
	movq $0, 16(%rax)
	ret

	.globl tess_rt_argc
tess_rt_argc:
	leaq tess_cli_state_area(%rip), %rax
	movq (%rax), %rax
	ret

	.globl tess_rt_argv
tess_rt_argv:
	leaq tess_cli_state_area(%rip), %rax
	movq 8(%rax), %rax
	ret

	.globl tess_rt_envp
tess_rt_envp:
	leaq tess_cli_state_area(%rip), %rax
	movq 16(%rax), %rax
	ret

# tess_rt_ffi_state() -> address of the FFI state area.
	.globl tess_rt_ffi_state
tess_rt_ffi_state:
	leaq tess_ffi_state_area(%rip), %rax
	ret

# The FFI guard (setjmp/longjmp boundary) is only armed by C ABI wrappers,
# which are produced on Linux in M22M. Keep the symbols resolvable.
	.globl tess_rt_ffi_guard_active
tess_rt_ffi_guard_active:
	xorl %eax, %eax
	ret

	.globl tess_rt_ffi_guard_jump
tess_rt_ffi_guard_jump:
	ret
