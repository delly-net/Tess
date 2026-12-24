# Tess runtime — Windows x86-64 platform shim (v0.5 M22O/M22U).
#
# Provides the runtime state block, the VirtualAlloc/VirtualFree primitives used
# by runtime/core/mem.tess, raw console/file I/O through kernel32, the
# filesystem primitives used by runtime/core/fs.tess, process exit, the panic
# state/frame storage and the CLI state. Written in the AT&T subset understood
# by the self-hosted assembler and follows the Win64 calling convention:
# integer arguments in rcx/rdx/r8/r9, 32 bytes of shadow space before every
# call, 16-byte stack alignment at each `call`.
#
# M22U console output: `tess_rt_write` probes fd 1/2 with `GetConsoleMode`.
# Console handles receive UTF-8 decoded to UTF-16 and written with
# `WriteConsoleW` (so non-ASCII text displays without `chcp 65001`); redirected
# handles keep the original `WriteFile` byte path. Pure-ASCII buffers also stay
# on `WriteFile` to avoid a conversion allocation per write. The decoder lives
# in `tess_console_encode` and writes into a `VirtualAlloc` staging buffer; the
# runtime is single-threaded, so one conversion at a time is sufficient.
#
# The functions are deliberately not marked `.type X, @function`: the COFF
# writer would emit `.pdata` unwind records for the `push rbp; mov rbp,rsp;
# sub rsp,N` shape, which these hand-written leaf helpers do not follow.
#
# Scope (M22O/M22P/M22R): allocator state, console/file-descriptor I/O,
# filesystem (open/close/seek/read/write/unlink/rmdir/getdents64 through the W
# API with UTF-8 ↔ UTF-16 conversion), process primitives, exit, command-line
# state and the FFI state block. The plugin loader primitives live in the
# separately pulled `runtime/platform/windows/plugin_os.s` member (M22R).
#
# Directory enumeration keeps a single context (handle + FindFirstFile state +
# search pattern). The runtime is single-threaded and `std::fs` never exposes
# directory handles, so one listing at a time is sufficient.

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
	.globl tess_panic_state_area
tess_panic_state_area:
	.quad 0
	.quad 0
	.quad 0
	.quad 0
	.quad 0

# Up to 64 Tess-level frames: name pointer and line, stored separately.
	.globl tess_panic_frame_names
tess_panic_frame_names:
	.zero 512
	.globl tess_panic_frame_lines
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
# offsets stay unchanged. M22Q arms the guard from the cdylib wrappers: the
# hook and buffer are owned by `runtime/platform/windows/ffi_guard.s`.
	.globl tess_ffi_state_area
tess_ffi_state_area:
	.quad 0
	.quad 0
	.quad 0
	.zero 256

# Returned when no error has been recorded yet.
tess_error_default_text:
	.byte 117, 110, 107, 110, 111, 119, 110, 32, 101, 114, 114, 111, 114, 0

# Empty string returned by `tess_abi_last_error` before any error is set.
tess_ffi_empty_string:
	.byte 0

# Filesystem scratch (M22O): UTF-16 path buffer, single directory enumeration
# context, UTF-16 search pattern (`<dir>\*`) and the WIN32_FIND_DATAW area
# (592 bytes plus slack).
tess_fs_wide:
	.zero 600
tess_fs_dir_handle:
	.quad 0
tess_fs_dir_find:
	.quad 0
tess_fs_dir_done:
	.quad 0
tess_fs_dir_pattern:
	.zero 600
tess_fs_find_data:
	.zero 600

# Process spawn scratch (M22P): UTF-8 command line, UTF-16 command line, a
# combined STARTUPINFOW + PROCESS_INFORMATION block, and the `cmd.exe /C call`
# prefix used by `tess_rt_spawn_shell`. The runtime is single-threaded, so one
# static area per kind is enough.
tess_proc_cmdline:
	.zero 8448
tess_proc_wide:
	.zero 16896
tess_proc_startup:
	.zero 128
tess_proc_shell_prefix:
	.byte 99, 109, 100, 46, 101, 120, 101, 32, 47, 67, 32, 99, 97, 108, 108, 32, 0

# Environment staging (v0.5 M24 third slice). Windows caps the environment
# block at 32767 WCHARs; UTF-8 expansion is at most 4 bytes per surrogate pair
# and an entry is at least `A=\0` (3 bytes), so both buffers are comfortably
# larger than the maximum. Kept in `.bss` so the zero-fill does not bloat the
# runtime archive.
	.section .bss
	.p2align 3
tess_env_utf8:
	.zero 131072
tess_env_ptrs:
	.zero 131072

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

# tess_console_encode(rcx = UTF-8 buffer, rdx = byte length,
#                     r8 = out_units pointer) -> rax = UTF-16 buffer or 0.
# M22U: converts with MultiByteToWideChar(CP_UTF8, 0, ...) into a
# VirtualAlloc'd staging buffer. Invalid UTF-8 is replaced with U+FFFD by the
# system (dwFlags = 0). The caller releases the buffer with
# tess_console_release. Returns 0 for empty input or allocation failure.
	.globl tess_console_encode
tess_console_encode:
	subq $104, %rsp
	movq %rcx, 48(%rsp)
	movq %rdx, 56(%rsp)
	movq %r8, 64(%rsp)
	movq %rcx, %r8
	movq %rdx, %r9
	movq $65001, %rcx
	xorl %edx, %edx
	movq $0, 32(%rsp)
	movq $0, 40(%rsp)
	call MultiByteToWideChar
	testl %eax, %eax
	jle .Lenc_fail
	movq %rax, 72(%rsp)
	movq 64(%rsp), %rcx
	movq %rax, (%rcx)
	movq %rax, %rdx
	addq %rdx, %rdx
	xorl %ecx, %ecx
	movq $0x3000, %r8
	movq $0x04, %r9
	call VirtualAlloc
	testq %rax, %rax
	je .Lenc_fail
	movq %rax, 80(%rsp)
	movq $65001, %rcx
	xorl %edx, %edx
	movq 48(%rsp), %r8
	movq 56(%rsp), %r9
	movq 80(%rsp), %rax
	movq %rax, 32(%rsp)
	movq 72(%rsp), %rax
	movq %rax, 40(%rsp)
	call MultiByteToWideChar
	testl %eax, %eax
	jle .Lenc_free_fail
	movq 80(%rsp), %rax
	addq $104, %rsp
	ret
.Lenc_free_fail:
	movq 80(%rsp), %rcx
	xorl %edx, %edx
	movq $0x8000, %r8
	call VirtualFree
.Lenc_fail:
	xorl %eax, %eax
	addq $104, %rsp
	ret

# tess_console_release(rcx = UTF-16 buffer) -> void.
	.globl tess_console_release
tess_console_release:
	subq $40, %rsp
	testq %rcx, %rcx
	je .Lrel_done
	xorl %edx, %edx
	movq $0x8000, %r8
	call VirtualFree
.Lrel_done:
	addq $40, %rsp
	ret

# tess_console_write(rcx = console HANDLE, rdx = UTF-8 buffer,
#                    r8 = byte length) -> rax = bytes accepted or -1.
# Pure-ASCII buffers keep the original WriteFile path (the console code page
# maps ASCII identically). Non-ASCII buffers are converted to UTF-16 and
# written with WriteConsoleW in 8192-unit chunks, advancing by the number of
# units actually written.
tess_console_write:
	subq $104, %rsp
	movq %rcx, 48(%rsp)
	movq %rdx, 56(%rsp)
	movq %r8, 64(%rsp)
	xorl %r10d, %r10d
.Lcw_scan:
	cmpq 64(%rsp), %r10
	jae .Lcw_ascii
	movq 56(%rsp), %rdx
	movzbl (%rdx,%r10), %eax
	cmpl $0x80, %eax
	jae .Lcw_wide
	addq $1, %r10
	jmp .Lcw_scan
.Lcw_ascii:
	movq 48(%rsp), %rcx
	movq 56(%rsp), %rdx
	movq 64(%rsp), %r8
	leaq 80(%rsp), %r9
	movq $0, 32(%rsp)
	call WriteFile
	testl %eax, %eax
	je .Lcw_fail
	movl 80(%rsp), %eax
	addq $104, %rsp
	ret
.Lcw_wide:
	movq 56(%rsp), %rcx
	movq 64(%rsp), %rdx
	leaq 72(%rsp), %r8
	call tess_console_encode
	testq %rax, %rax
	je .Lcw_ascii
	movq %rax, 88(%rsp)
	movq $0, 96(%rsp)
.Lcw_write_loop:
	movq 72(%rsp), %rax
	cmpq 96(%rsp), %rax
	jbe .Lcw_write_done
	subq 96(%rsp), %rax
	cmpq $8192, %rax
	jbe .Lcw_have_n
	movq $8192, %rax
.Lcw_have_n:
	movq %rax, %r8
	movq 88(%rsp), %rdx
	movq 96(%rsp), %rcx
	addq %rcx, %rcx
	addq %rcx, %rdx
	movq 48(%rsp), %rcx
	leaq 80(%rsp), %r9
	movq $0, 32(%rsp)
	call WriteConsoleW
	testl %eax, %eax
	je .Lcw_write_fail
	movq 80(%rsp), %rax
	testq %rax, %rax
	je .Lcw_write_fail
	addq %rax, 96(%rsp)
	jmp .Lcw_write_loop
.Lcw_write_done:
	movq 88(%rsp), %rcx
	call tess_console_release
	movq 64(%rsp), %rax
	addq $104, %rsp
	ret
.Lcw_write_fail:
	movq 88(%rsp), %rcx
	call tess_console_release
.Lcw_fail:
	movq $-1, %rax
	addq $104, %rsp
	ret

# tess_rt_write(fd, buffer, length) -> bytes written, or a negative errno.
# fds 1 and 2 map to STD_OUTPUT_HANDLE (-11) and STD_ERROR_HANDLE (-12); any
# other value is a Win32 file HANDLE returned by tess_rt_open. Console handles
# (GetConsoleMode succeeds) take the WriteConsoleW path (M22U).
	.globl tess_rt_write
tess_rt_write:
	subq $72, %rsp
	movq %rdx, 48(%rsp)
	movq %r8, 56(%rsp)
	cmpq $1, %rcx
	je .Ltess_write_out
	cmpq $2, %rcx
	je .Ltess_write_err
	movq 48(%rsp), %rdx
	movq 56(%rsp), %r8
	leaq 64(%rsp), %r9
	movq $0, 32(%rsp)
	call WriteFile
	testl %eax, %eax
	je .Ltess_write_errno
	movl 64(%rsp), %eax
	addq $72, %rsp
	ret
.Ltess_write_out:
	movq $-11, %rcx
	jmp .Ltess_write_get
.Ltess_write_err:
	movq $-12, %rcx
.Ltess_write_get:
	call GetStdHandle
	movq %rax, 32(%rsp)
	movq %rax, %rcx
	leaq 40(%rsp), %rdx
	call GetConsoleMode
	testl %eax, %eax
	je .Ltess_write_plain
	movq 32(%rsp), %rcx
	movq 48(%rsp), %rdx
	movq 56(%rsp), %r8
	call tess_console_write
	addq $72, %rsp
	ret
.Ltess_write_plain:
	movq 32(%rsp), %rcx
	movq 48(%rsp), %rdx
	movq 56(%rsp), %r8
	leaq 64(%rsp), %r9
	movq $0, 32(%rsp)
	call WriteFile
	testl %eax, %eax
	je .Ltess_write_fail
	movl 64(%rsp), %eax
	addq $72, %rsp
	ret
.Ltess_write_fail:
	movq $-1, %rax
	addq $72, %rsp
	ret
.Ltess_write_errno:
	call tess_fs_error_code
	addq $72, %rsp
	ret

# tess_rt_read(fd, buffer, length) -> bytes read (0 at EOF), or a negative
# errno. fd 0 maps to STD_INPUT_HANDLE (-10); any other value is a Win32 file
# HANDLE returned by tess_rt_open.
	.globl tess_rt_read
tess_rt_read:
	subq $72, %rsp
	movq %rdx, 48(%rsp)
	movq %r8, 56(%rsp)
	cmpq $0, %rcx
	jne .Ltess_read_handle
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
	movl 64(%rsp), %eax
	addq $72, %rsp
	ret
.Ltess_read_handle:
	movq 48(%rsp), %rdx
	movq 56(%rsp), %r8
	leaq 64(%rsp), %r9
	movq $0, 32(%rsp)
	call ReadFile
	testl %eax, %eax
	je .Ltess_read_errno
	movl 64(%rsp), %eax
	addq $72, %rsp
	ret
.Ltess_read_fail:
	movq $-1, %rax
	addq $72, %rsp
	ret
.Ltess_read_errno:
	call tess_fs_error_code
	addq $72, %rsp
	ret

# tess_rt_exit(code) -> never returns.
	.globl tess_rt_exit
tess_rt_exit:
	subq $40, %rsp
	call ExitProcess
	ud2

# tess_set_args(argc, argv) -> Unit
# Windows passes no envp at the entry point; `tess_rt_envp` builds it lazily
# from `GetEnvironmentStringsW` on first use (v0.5 M24 third slice).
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

# tess_rt_envp() -> UTF-8 `NAME=value\0...\0` pointer array.
# Built once from the UTF-16 `GetEnvironmentStringsW` block and cached in the
# CLI state. The source block and the converted data live for the process
# lifetime (the runtime is single-threaded and exits with the process).
	.globl tess_rt_envp
tess_rt_envp:
	leaq tess_cli_state_area(%rip), %rax
	movq 16(%rax), %rax
	testq %rax, %rax
	jne .Ltess_envp_done
	pushq %rbp
	movq %rsp, %rbp
	pushq %rbx
	pushq %rsi
	pushq %rdi
	pushq %r12
	subq $64, %rsp
	call GetEnvironmentStringsW
	testq %rax, %rax
	je .Ltess_envp_fail
	movq %rax, %rbx
	# Find the final double NUL; wchar_len includes the last entry terminator.
	xorl %ecx, %ecx
.Ltess_envp_scan:
	movzwq (%rbx,%rcx,2), %rdx
	testl %edx, %edx
	jne .Ltess_envp_scan_next
	movzwq 2(%rbx,%rcx,2), %rdx
	testl %edx, %edx
	je .Ltess_envp_scan_done
.Ltess_envp_scan_next:
	addq $1, %rcx
	jmp .Ltess_envp_scan
.Ltess_envp_scan_done:
	addq $1, %rcx
	movq %rcx, %r12
	leaq tess_env_utf8(%rip), %rdi
	# WideCharToMultiByte(CP_UTF8, 0, block, wchar_len, utf8, cap, 0, 0)
	movq $65001, %rcx
	xorl %edx, %edx
	movq %rbx, %r8
	movq %r12, %r9
	movq %rdi, 32(%rsp)
	movq $131072, %rax
	movq %rax, 40(%rsp)
	xorl %eax, %eax
	movq %rax, 48(%rsp)
	movq %rax, 56(%rsp)
	call WideCharToMultiByte
	testl %eax, %eax
	jle .Ltess_envp_fail
	movslq %eax, %rsi
	# Split the converted multi-string into a NULL-terminated pointer array.
	leaq tess_env_ptrs(%rip), %rdx
	movq %rdi, %r8
	xorl %r9d, %r9d
.Ltess_envp_entries:
	movq %r8, (%rdx,%r9,8)
	addq $1, %r9
.Ltess_envp_advance:
	movzbq (%r8), %rax
	addq $1, %r8
	testl %eax, %eax
	jne .Ltess_envp_advance
	leaq (%rdi,%rsi), %rcx
	cmpq %rcx, %r8
	jb .Ltess_envp_entries
	xorl %eax, %eax
	movq %rax, (%rdx,%r9,8)
	leaq tess_cli_state_area(%rip), %rax
	movq %rdx, 16(%rax)
	movq %rdx, %rax
	jmp .Ltess_envp_restore
.Ltess_envp_fail:
	xorl %eax, %eax
.Ltess_envp_restore:
	addq $64, %rsp
	popq %r12
	popq %rdi
	popq %rsi
	popq %rbx
	popq %rbp
.Ltess_envp_done:
	ret

# tess_rt_ffi_state() -> address of the FFI state area.
	.globl tess_rt_ffi_state
tess_rt_ffi_state:
	leaq tess_ffi_state_area(%rip), %rax
	ret

# tess_rt_ffi_guard_active() -> 1 while a C ABI wrapper has armed the guard.
	.globl tess_rt_ffi_guard_active
tess_rt_ffi_guard_active:
	leaq tess_ffi_state_area(%rip), %rax
	movq 8(%rax), %rax
	ret

# tess_rt_ffi_guard_jump(): called by panic.tess after recording the guard
# error. When armed, clear the flag and jump through the hook installed by
# `ffi_guard.obj`; otherwise return so the normal panic report runs. This unit
# stays CRT-free: the longjmp thunk lives in the separately pulled member.
	.globl tess_rt_ffi_guard_jump
tess_rt_ffi_guard_jump:
	leaq tess_ffi_state_area(%rip), %rax
	movq 8(%rax), %rdx
	testq %rdx, %rdx
	je .Ltess_ffi_guard_jump_done
	movq 16(%rax), %rcx
	testq %rcx, %rcx
	je .Ltess_ffi_guard_jump_done
	xorl %edx, %edx
	movq %rdx, 8(%rax)
	subq $40, %rsp
	call *%rcx
	addq $40, %rsp
.Ltess_ffi_guard_jump_done:
	ret

# The 16-byte C ABI views below return {data, len} through a hidden sret
# pointer: Win64 returns aggregates of 8 bytes or less in rax, so a 16-byte
# view arrives as an implicit first argument in rcx (the internal Tess ABI
# uses the same hidden pointer). The functions write the view to [rcx] and
# return that pointer in rax. They only read the layouts shared with
# runtime.c and never allocate.

# tess_abi_last_error(sret) -> {TessStr *error->data, error->len}; empty unset.
	.globl tess_abi_last_error
tess_abi_last_error:
	movq %rcx, %rax
	movq tess_ffi_state_area(%rip), %rdx
	testq %rdx, %rdx
	je .Ltess_abi_last_error_empty
	movq 8(%rdx), %r8
	movq 16(%rdx), %rdx
	movq %rdx, 0(%rcx)
	movq %r8, 8(%rcx)
	ret
.Ltess_abi_last_error_empty:
	leaq tess_ffi_empty_string(%rip), %rdx
	movq %rdx, 0(%rcx)
	movq $0, 8(%rcx)
	ret

# tess_abi_string_view(sret, TessStr *s) -> {s->data, s->len}, or {NULL, 0}.
	.globl tess_abi_string_view
tess_abi_string_view:
	movq %rcx, %rax
	testq %rdx, %rdx
	je .Ltess_abi_string_view_null
	movq 8(%rdx), %r8
	movq 16(%rdx), %rdx
	movq %rdx, 0(%rcx)
	movq %r8, 8(%rcx)
	ret
.Ltess_abi_string_view_null:
	movq $0, 0(%rcx)
	movq $0, 8(%rcx)
	ret

# tess_abi_array_view(sret, TessArray *a) -> {a->data, a->len}, or {NULL, 0}.
	.globl tess_abi_array_view
tess_abi_array_view:
	movq %rcx, %rax
	testq %rdx, %rdx
	je .Ltess_abi_array_view_null
	movq 8(%rdx), %r8
	movq (%rdx), %rdx
	movq %rdx, 0(%rcx)
	movq %r8, 8(%rcx)
	ret
.Ltess_abi_array_view_null:
	movq $0, 0(%rcx)
	movq $0, 8(%rcx)
	ret

# ---------------------------------------------------------------------------
# Filesystem primitives (M22O), consumed by runtime/core/fs.tess.
# ---------------------------------------------------------------------------

# tess_fs_ansi_to_wide(rcx = UTF-8 path, rdx = UTF-16 buffer, r8 = capacity)
#   -> rax = UTF-16 code units including the NUL, or 0 on failure.
# Uses MultiByteToWideChar with CP_UTF8 so Tess string literals round-trip.
tess_fs_ansi_to_wide:
	subq $56, %rsp
	movq %rdx, 32(%rsp)
	movq %r8, 40(%rsp)
	movq %rcx, %r8
	movq $65001, %rcx
	xorl %edx, %edx
	movq $-1, %r9
	call MultiByteToWideChar
	addq $56, %rsp
	ret

# tess_fs_map_error(rdi = Win32 error code) -> rax = negative errno.
tess_fs_map_error:
	cmpq $2, %rdi
	je .Lfs_err_noent
	cmpq $3, %rdi
	je .Lfs_err_noent
	cmpq $5, %rdi
	je .Lfs_err_access
	cmpq $32, %rdi
	je .Lfs_err_pipe
	cmpq $87, %rdi
	je .Lfs_err_inval
	cmpq $109, %rdi
	je .Lfs_err_pipe
	cmpq $145, %rdi
	je .Lfs_err_access
	cmpq $183, %rdi
	je .Lfs_err_exist
	cmpq $206, %rdi
	je .Lfs_err_nametoolong
	cmpq $267, %rdi
	je .Lfs_err_notdir
	movq $-5, %rax
	ret
.Lfs_err_noent:
	movq $-2, %rax
	ret
.Lfs_err_access:
	movq $-13, %rax
	ret
.Lfs_err_inval:
	movq $-22, %rax
	ret
.Lfs_err_exist:
	movq $-17, %rax
	ret
.Lfs_err_nametoolong:
	movq $-36, %rax
	ret
.Lfs_err_notdir:
	movq $-20, %rax
	ret
.Lfs_err_pipe:
	movq $-32, %rax
	ret

# tess_fs_error_code() -> rax = negative errno mapped from GetLastError().
# Must be called immediately after the failing Win32 call.
tess_fs_error_code:
	subq $40, %rsp
	call GetLastError
	movq %rax, %rdi
	addq $40, %rsp
	jmp tess_fs_map_error

# tess_rt_open(path, flags) -> Win32 file HANDLE, or a negative errno.
# flags: 0 = read (with backup semantics so directories are visible to
# `exists`), 577 = write/create/truncate, 65536 = directory.
	.globl tess_rt_open
tess_rt_open:
	subq $120, %rsp
	movq %rcx, 80(%rsp)
	movq %rdx, 88(%rsp)
	cmpq $65536, %rdx
	je .Lopen_dir
	cmpq $0, %rdx
	je .Lopen_read
	cmpq $577, %rdx
	je .Lopen_write
	movq $-22, %rax
	addq $120, %rsp
	ret
.Lopen_read:
	movq 80(%rsp), %rcx
	leaq tess_fs_wide(%rip), %rdx
	movq $300, %r8
	call tess_fs_ansi_to_wide
	testl %eax, %eax
	je .Lopen_inval
	leaq tess_fs_wide(%rip), %rcx
	movl $0x80000000, %edx
	movl $7, %r8d
	xorl %r9d, %r9d
	movq $3, 32(%rsp)
	movq $0x02000080, 40(%rsp)
	movq $0, 48(%rsp)
	call CreateFileW
	cmpq $-1, %rax
	je .Lopen_gle
	addq $120, %rsp
	ret
.Lopen_write:
	movq 80(%rsp), %rcx
	leaq tess_fs_wide(%rip), %rdx
	movq $300, %r8
	call tess_fs_ansi_to_wide
	testl %eax, %eax
	je .Lopen_inval
	leaq tess_fs_wide(%rip), %rcx
	movl $0x40000000, %edx
	movl $7, %r8d
	xorl %r9d, %r9d
	movq $2, 32(%rsp)
	movq $0x80, 40(%rsp)
	movq $0, 48(%rsp)
	call CreateFileW
	cmpq $-1, %rax
	je .Lopen_gle
	addq $120, %rsp
	ret
.Lopen_dir:
	movq 80(%rsp), %rcx
	leaq tess_fs_wide(%rip), %rdx
	movq $300, %r8
	call tess_fs_ansi_to_wide
	testl %eax, %eax
	je .Lopen_inval
	leaq tess_fs_wide(%rip), %rcx
	call GetFileAttributesW
	cmpl $-1, %eax
	je .Lopen_gle
	movl %eax, 104(%rsp)
	andl $16, %eax
	testl %eax, %eax
	je .Lopen_notdir
	# Build `<dir>\*` in the search-pattern buffer.
	movq 80(%rsp), %rcx
	leaq tess_fs_dir_pattern(%rip), %rdx
	movq $296, %r8
	call tess_fs_ansi_to_wide
	testl %eax, %eax
	je .Lopen_inval
	leaq tess_fs_dir_pattern(%rip), %rdx
	movl %eax, %ecx
	subq $1, %rcx
	addq %rcx, %rcx
	addq %rcx, %rdx
	movl $0x002a005c, %eax
	movl %eax, (%rdx)
	# Open the directory itself (desired access 0 + FILE_FLAG_BACKUP_SEMANTICS).
	leaq tess_fs_wide(%rip), %rcx
	xorl %edx, %edx
	movl $7, %r8d
	xorl %r9d, %r9d
	movq $3, 32(%rsp)
	movq $0x02000000, 40(%rsp)
	movq $0, 48(%rsp)
	call CreateFileW
	cmpq $-1, %rax
	je .Lopen_gle
	movq %rax, 96(%rsp)
	# Close any previously leaked enumeration context.
	leaq tess_fs_dir_find(%rip), %rdx
	movq (%rdx), %rcx
	testq %rcx, %rcx
	je .Lopen_no_old_find
	call FindClose
.Lopen_no_old_find:
	leaq tess_fs_dir_find(%rip), %rdx
	movq $0, (%rdx)
	leaq tess_fs_dir_done(%rip), %rdx
	movq $0, (%rdx)
	leaq tess_fs_dir_handle(%rip), %rdx
	movq (%rdx), %rcx
	testq %rcx, %rcx
	je .Lopen_no_old_handle
	call CloseHandle
.Lopen_no_old_handle:
	movq 96(%rsp), %rax
	leaq tess_fs_dir_handle(%rip), %rdx
	movq %rax, (%rdx)
	addq $120, %rsp
	ret
.Lopen_inval:
	movq $-22, %rax
	addq $120, %rsp
	ret
.Lopen_notdir:
	movq $-20, %rax
	addq $120, %rsp
	ret
.Lopen_gle:
	call tess_fs_error_code
	addq $120, %rsp
	ret

# tess_rt_close(fd) -> 0, or a negative errno.
	.globl tess_rt_close
tess_rt_close:
	subq $56, %rsp
	movq %rcx, 32(%rsp)
	leaq tess_fs_dir_handle(%rip), %rdx
	cmpq (%rdx), %rcx
	jne .Lclose_plain
	leaq tess_fs_dir_find(%rip), %rdx
	movq (%rdx), %rcx
	testq %rcx, %rcx
	je .Lclose_no_find
	call FindClose
.Lclose_no_find:
	leaq tess_fs_dir_find(%rip), %rdx
	movq $0, (%rdx)
	leaq tess_fs_dir_done(%rip), %rdx
	movq $0, (%rdx)
	leaq tess_fs_dir_handle(%rip), %rdx
	movq $0, (%rdx)
	movq 32(%rsp), %rcx
.Lclose_plain:
	call CloseHandle
	testl %eax, %eax
	je .Lclose_fail
	xorl %eax, %eax
	addq $56, %rsp
	ret
.Lclose_fail:
	call tess_fs_error_code
	addq $56, %rsp
	ret

# tess_rt_lseek(fd, offset, whence) -> new offset, or a negative errno.
	.globl tess_rt_lseek
tess_rt_lseek:
	subq $56, %rsp
	movq %r8, %r9
	leaq 32(%rsp), %r8
	call SetFilePointerEx
	testl %eax, %eax
	je .Llseek_fail
	movq 32(%rsp), %rax
	addq $56, %rsp
	ret
.Llseek_fail:
	call tess_fs_error_code
	addq $56, %rsp
	ret

# tess_rt_unlink(path) -> 0, or a negative errno.
	.globl tess_rt_unlink
tess_rt_unlink:
	subq $56, %rsp
	leaq tess_fs_wide(%rip), %rdx
	movq $300, %r8
	call tess_fs_ansi_to_wide
	testl %eax, %eax
	je .Lunlink_inval
	leaq tess_fs_wide(%rip), %rcx
	call DeleteFileW
	testl %eax, %eax
	je .Lunlink_fail
	xorl %eax, %eax
	addq $56, %rsp
	ret
.Lunlink_inval:
	movq $-22, %rax
	addq $56, %rsp
	ret
.Lunlink_fail:
	# `DeleteFileW` reports a directory as ERROR_ACCESS_DENIED. Surface that
	# as EISDIR so `tess_fs_remove` falls back to `RemoveDirectoryW`.
	call GetLastError
	movq %rax, 40(%rsp)
	movq %rax, %rdi
	cmpq $5, %rax
	jne .Lunlink_map
	leaq tess_fs_wide(%rip), %rcx
	call GetFileAttributesW
	cmpl $-1, %eax
	je .Lunlink_restore
	andl $16, %eax
	testl %eax, %eax
	je .Lunlink_restore
	movq $-21, %rax
	addq $56, %rsp
	ret
.Lunlink_restore:
	movq 40(%rsp), %rdi
.Lunlink_map:
	call tess_fs_map_error
	addq $56, %rsp
	ret

# tess_rt_rmdir(path) -> 0, or a negative errno.
	.globl tess_rt_rmdir
tess_rt_rmdir:
	subq $56, %rsp
	leaq tess_fs_wide(%rip), %rdx
	movq $300, %r8
	call tess_fs_ansi_to_wide
	testl %eax, %eax
	je .Lrmdir_inval
	leaq tess_fs_wide(%rip), %rcx
	call RemoveDirectoryW
	testl %eax, %eax
	je .Lrmdir_fail
	xorl %eax, %eax
	addq $56, %rsp
	ret
.Lrmdir_inval:
	movq $-22, %rax
	addq $56, %rsp
	ret
.Lrmdir_fail:
	call tess_fs_error_code
	addq $56, %rsp
	ret

# tess_rt_mkdir(path) -> 0, or a negative errno.
	.globl tess_rt_mkdir
tess_rt_mkdir:
	subq $56, %rsp
	leaq tess_fs_wide(%rip), %rdx
	movq $300, %r8
	call tess_fs_ansi_to_wide
	testl %eax, %eax
	je .Lmkdir_inval
	leaq tess_fs_wide(%rip), %rcx
	xorl %edx, %edx
	call CreateDirectoryW
	testl %eax, %eax
	je .Lmkdir_fail
	xorl %eax, %eax
	addq $56, %rsp
	ret
.Lmkdir_inval:
	movq $-22, %rax
	addq $56, %rsp
	ret
.Lmkdir_fail:
	call tess_fs_error_code
	addq $56, %rsp
	ret

# tess_rt_error_buffer() -> address of the 512-byte last-error buffer.
	.globl tess_rt_error_buffer
tess_rt_error_buffer:
	leaq tess_error_area(%rip), %rax
	ret

# tess_rt_error_default() -> address of the "unknown error" C string.
	.globl tess_rt_error_default
tess_rt_error_default:
	leaq tess_error_default_text(%rip), %rax
	ret

# tess_rt_getdents64(fd, buffer, length) -> bytes written, 0 at end, or a
# negative errno. Records use the Linux dirent64 layout expected by fs.tess
# (ino/off = 0, reclen at 16, d_type at 18, NUL-terminated UTF-8 name at 19).
	.globl tess_rt_getdents64
tess_rt_getdents64:
	subq $120, %rsp
	movq %rdx, 80(%rsp)
	movq %r8, 88(%rsp)
	movq $0, 96(%rsp)
	leaq tess_fs_dir_handle(%rip), %rdx
	cmpq (%rdx), %rcx
	jne .Ldents_badf
	cmpq $32, %r8
	jb .Ldents_inval
	leaq tess_fs_dir_done(%rip), %rax
	movq (%rax), %rax
	testq %rax, %rax
	jne .Ldents_zero
	leaq tess_fs_dir_find(%rip), %rax
	movq (%rax), %rax
	testq %rax, %rax
	jne .Ldents_loop
	leaq tess_fs_dir_pattern(%rip), %rcx
	leaq tess_fs_find_data(%rip), %rdx
	call FindFirstFileW
	cmpq $-1, %rax
	jne .Ldents_first_ok
	call tess_fs_error_code
	cmpq $-2, %rax
	jne .Ldents_fail
	leaq tess_fs_dir_done(%rip), %rdx
	movq $1, (%rdx)
	xorl %eax, %eax
	addq $120, %rsp
	ret
.Ldents_first_ok:
	leaq tess_fs_dir_find(%rip), %rdx
	movq %rax, (%rdx)
.Ldents_loop:
	movq 96(%rsp), %rcx
	movq 80(%rsp), %rdx
	addq %rcx, %rdx
	movq %rdx, 104(%rsp)
	movq 88(%rsp), %r8
	subq %rcx, %r8
	cmpq $32, %r8
	jb .Ldents_done
	movq $0, (%rdx)
	movq $0, 8(%rdx)
	movq 104(%rsp), %rdx
	addq $19, %rdx
	movq 88(%rsp), %rax
	subq 96(%rsp), %rax
	subq $19, %rax
	movq %rax, 40(%rsp)
	movq %rdx, 32(%rsp)
	movq $0, 48(%rsp)
	movq $0, 56(%rsp)
	leaq tess_fs_find_data(%rip), %r8
	addq $44, %r8
	movq $65001, %rcx
	xorl %edx, %edx
	movq $-1, %r9
	call WideCharToMultiByte
	testl %eax, %eax
	je .Ldents_done
	movl %eax, %ecx
	addq $19, %rcx
	addq $7, %rcx
	andq $-8, %rcx
	movq %rcx, 112(%rsp)
	movq 104(%rsp), %rdx
	movl %ecx, %eax
	movw %ax, 16(%rdx)
	leaq tess_fs_find_data(%rip), %rax
	movl (%rax), %ecx
	andl $16, %ecx
	testl %ecx, %ecx
	je .Ldents_file
	movl $4, %eax
	movb %al, 18(%rdx)
	jmp .Ldents_type_done
.Ldents_file:
	movl $8, %eax
	movb %al, 18(%rdx)
.Ldents_type_done:
	movq 112(%rsp), %rax
	addq 96(%rsp), %rax
	movq %rax, 96(%rsp)
	leaq tess_fs_dir_find(%rip), %rdx
	movq (%rdx), %rcx
	leaq tess_fs_find_data(%rip), %rdx
	call FindNextFileW
	testl %eax, %eax
	jne .Ldents_loop
	leaq tess_fs_dir_find(%rip), %rdx
	movq (%rdx), %rcx
	testq %rcx, %rcx
	je .Ldents_mark_done
	call FindClose
.Ldents_mark_done:
	leaq tess_fs_dir_find(%rip), %rdx
	movq $0, (%rdx)
	leaq tess_fs_dir_done(%rip), %rdx
	movq $1, (%rdx)
.Ldents_done:
	movq 96(%rsp), %rax
	addq $120, %rsp
	ret
.Ldents_zero:
	xorl %eax, %eax
	addq $120, %rsp
	ret
.Ldents_badf:
	movq $-9, %rax
	addq $120, %rsp
	ret
.Ldents_inval:
	movq $-22, %rax
	addq $120, %rsp
	ret
.Ldents_fail:
	addq $120, %rsp
	ret

# ---------------------------------------------------------------------------
# Process primitives (M22P), consumed by runtime/core/process.tess.
# ---------------------------------------------------------------------------

# tess_rt_shell_quote_char() -> 34 (`"` on Windows).
	.globl tess_rt_shell_quote_char
tess_rt_shell_quote_char:
	movl $34, %eax
	ret

# tess_rt_set_noinherit(handle) -> 0, or -1 on failure.
# Clears HANDLE_FLAG_INHERIT so parent-side pipe ends are not inherited by
# children created later.
	.globl tess_rt_set_noinherit
tess_rt_set_noinherit:
	subq $40, %rsp
	movl $1, %edx
	xorl %r8d, %r8d
	call SetHandleInformation
	testl %eax, %eax
	je .Lnoinherit_fail
	xorl %eax, %eax
	addq $40, %rsp
	ret
.Lnoinherit_fail:
	movq $-1, %rax
	addq $40, %rsp
	ret

# tess_rt_pipe(fds) -> 0, or a negative errno.
# Creates an anonymous pipe with inheritable handles and stores the read and
# write HANDLEs at fds+0 / fds+8.
	.globl tess_rt_pipe
tess_rt_pipe:
	subq $120, %rsp
	movq %rcx, 96(%rsp)
	movl $24, %eax
	movl %eax, 32(%rsp)
	movq $0, 40(%rsp)
	movl $1, %eax
	movl %eax, 48(%rsp)
	leaq 56(%rsp), %rcx
	leaq 64(%rsp), %rdx
	leaq 32(%rsp), %r8
	xorl %r9d, %r9d
	call CreatePipe
	testl %eax, %eax
	je .Lpipe_fail
	movq 96(%rsp), %rdx
	movq 56(%rsp), %rax
	movq %rax, (%rdx)
	movq 64(%rsp), %rax
	movq %rax, 8(%rdx)
	xorl %eax, %eax
	addq $120, %rsp
	ret
.Lpipe_fail:
	call tess_fs_error_code
	addq $120, %rsp
	ret

# tess_proc_create(stdin, stdout, stderr) -> process HANDLE, or 0.
# Builds STARTUPINFOW from the UTF-8 command line in `tess_proc_cmdline`,
# calls CreateProcessW with inherited std handles and closes the thread
# handle. Negative handle arguments mean "inherit the matching std handle".
tess_proc_create:
	subq $120, %rsp
	movq %rcx, 88(%rsp)
	movq %rdx, 96(%rsp)
	movq %r8, 104(%rsp)
	leaq tess_proc_wide(%rip), %rax
	movq %rax, 32(%rsp)
	movq $8400, 40(%rsp)
	movq $65001, %rcx
	xorl %edx, %edx
	leaq tess_proc_cmdline(%rip), %r8
	movq $-1, %r9
	call MultiByteToWideChar
	testl %eax, %eax
	je .Lcreate_fail
	movq 88(%rsp), %rcx
	testq %rcx, %rcx
	jns .Lcreate_in_ok
	movq $-10, %rcx
	call GetStdHandle
	movq %rax, 88(%rsp)
.Lcreate_in_ok:
	movq 96(%rsp), %rcx
	testq %rcx, %rcx
	jns .Lcreate_out_ok
	movq $-11, %rcx
	call GetStdHandle
	movq %rax, 96(%rsp)
.Lcreate_out_ok:
	movq 104(%rsp), %rcx
	testq %rcx, %rcx
	jns .Lcreate_err_ok
	movq $-12, %rcx
	call GetStdHandle
	movq %rax, 104(%rsp)
.Lcreate_err_ok:
	leaq tess_proc_startup(%rip), %rdi
	movl $128, %ecx
	xorl %eax, %eax
	rep stosb
	leaq tess_proc_startup(%rip), %rax
	movl $104, %ecx
	movl %ecx, (%rax)
	movl $256, %ecx
	movl %ecx, 60(%rax)
	movq 88(%rsp), %rcx
	movq %rcx, 80(%rax)
	movq 96(%rsp), %rcx
	movq %rcx, 88(%rax)
	movq 104(%rsp), %rcx
	movq %rcx, 96(%rax)
	movq %rax, 64(%rsp)
	leaq 104(%rax), %rcx
	movq %rcx, 72(%rsp)
	xorl %ecx, %ecx
	leaq tess_proc_wide(%rip), %rdx
	xorl %r8d, %r8d
	xorl %r9d, %r9d
	movq $1, 32(%rsp)
	movq $0, 40(%rsp)
	movq $0, 48(%rsp)
	movq $0, 56(%rsp)
	call CreateProcessW
	testl %eax, %eax
	je .Lcreate_fail
	leaq tess_proc_startup(%rip), %rax
	movq 112(%rax), %rcx
	call CloseHandle
	leaq tess_proc_startup(%rip), %rax
	movq 104(%rax), %rax
	addq $120, %rsp
	ret
.Lcreate_fail:
	xorl %eax, %eax
	addq $120, %rsp
	ret

# tess_rt_spawn_shell(command, stdin, stdout, stderr) -> process HANDLE, or 0.
# Runs `cmd.exe /C call <command>`; the command string was already quoted by
# runtime/core/process.tess with the Windows quote style.
	.globl tess_rt_spawn_shell
tess_rt_spawn_shell:
	subq $72, %rsp
	movq %rdx, 32(%rsp)
	movq %r8, 40(%rsp)
	movq %r9, 48(%rsp)
	movq %rcx, 56(%rsp)
	leaq tess_proc_shell_prefix(%rip), %rsi
	leaq tess_proc_cmdline(%rip), %rdi
	xorl %ecx, %ecx
	xorl %r8d, %r8d
.Lsh_prefix:
	movb (%rsi,%rcx), %al
	cmpb $0, %al
	je .Lsh_cmd_start
	movb %al, (%rdi,%r8)
	addq $1, %rcx
	addq $1, %r8
	jmp .Lsh_prefix
.Lsh_cmd_start:
	movq 56(%rsp), %rsi
	xorl %ecx, %ecx
.Lsh_cmd:
	movb (%rsi,%rcx), %al
	cmpb $0, %al
	je .Lsh_done
	cmpl $8447, %r8d
	jge .Lsh_fail
	movb %al, (%rdi,%r8)
	addq $1, %rcx
	addq $1, %r8
	jmp .Lsh_cmd
.Lsh_done:
	movl $0, %eax
	movb %al, (%rdi,%r8)
	movq 32(%rsp), %rcx
	movq 40(%rsp), %rdx
	movq 48(%rsp), %r8
	call tess_proc_create
	addq $72, %rsp
	ret
.Lsh_fail:
	xorl %eax, %eax
	addq $72, %rsp
	ret

# tess_rt_spawn_program(argv, stdin, stdout, stderr) -> process HANDLE, or 0.
# Joins the NUL-terminated UTF-8 argv vector into a quoted Windows command
# line (double quotes, `\"` escaping), then calls CreateProcessW directly so
# PATH lookup and argv layout match the POSIX exec path.
	.globl tess_rt_spawn_program
tess_rt_spawn_program:
	subq $72, %rsp
	movq %rdx, 32(%rsp)
	movq %r8, 40(%rsp)
	movq %r9, 48(%rsp)
	movq %rcx, 56(%rsp)
	leaq tess_proc_cmdline(%rip), %rdi
	xorl %r8d, %r8d
	xorl %r9d, %r9d
	leaq tess_proc_cmdline(%rip), %rdi
.Lpr_token:
	movq 56(%rsp), %rsi
	movq (%rsi,%r9,8), %r10
	testq %r10, %r10
	je .Lpr_done
	testl %r8d, %r8d
	je .Lpr_quote
	cmpl $8446, %r8d
	jge .Lpr_fail
	movl $32, %eax
	movb %al, (%rdi,%r8)
	addq $1, %r8
.Lpr_quote:
	cmpl $8446, %r8d
	jge .Lpr_fail
	movl $34, %eax
	movb %al, (%rdi,%r8)
	addq $1, %r8
	xorl %ecx, %ecx
.Lpr_char:
	movb (%r10,%rcx), %al
	cmpb $0, %al
	je .Lpr_close
	cmpb $34, %al
	jne .Lpr_plain
	cmpl $8445, %r8d
	jge .Lpr_fail
	movl $92, %edx
	movb %dl, (%rdi,%r8)
	addq $1, %r8
.Lpr_plain:
	cmpl $8446, %r8d
	jge .Lpr_fail
	movb %al, (%rdi,%r8)
	addq $1, %r8
	addq $1, %rcx
	jmp .Lpr_char
.Lpr_close:
	cmpl $8446, %r8d
	jge .Lpr_fail
	movl $34, %eax
	movb %al, (%rdi,%r8)
	addq $1, %r8
	addq $1, %r9
	jmp .Lpr_token
.Lpr_done:
	movl $0, %eax
	movb %al, (%rdi,%r8)
	movq 32(%rsp), %rcx
	movq 40(%rsp), %rdx
	movq 48(%rsp), %r8
	call tess_proc_create
	addq $72, %rsp
	ret
.Lpr_fail:
	xorl %eax, %eax
	addq $72, %rsp
	ret

# tess_rt_wait4(handle, status, options, rusage) -> handle, 0 while running,
# or -1. `options & 1` is WNOHANG. The status is encoded as `code << 8` so the
# shared POSIX wait-status decoder in process.tess keeps working. The process
# HANDLE is closed once exit has been observed.
	.globl tess_rt_wait4
tess_rt_wait4:
	subq $88, %rsp
	movq %rcx, 56(%rsp)
	movq %rdx, 64(%rsp)
	movq $-1, %rdx
	movq %r8, %rax
	andq $1, %rax
	je .Lwait_call
	xorl %edx, %edx
.Lwait_call:
	movq 56(%rsp), %rcx
	call WaitForSingleObject
	cmpl $0, %eax
	je .Lwait_exited
	cmpl $258, %eax
	je .Lwait_running
	movq $-1, %rax
	addq $88, %rsp
	ret
.Lwait_running:
	xorl %eax, %eax
	addq $88, %rsp
	ret
.Lwait_exited:
	movq 56(%rsp), %rcx
	leaq 72(%rsp), %rdx
	call GetExitCodeProcess
	movq 72(%rsp), %rax
	movq $255, %rcx
	andq %rcx, %rax
	movq $256, %rcx
	imulq %rcx, %rax
	movq 64(%rsp), %rdx
	movq %rax, (%rdx)
	movq 56(%rsp), %rcx
	call CloseHandle
	movq 56(%rsp), %rax
	addq $88, %rsp
	ret

# tess_poll_stdin_ready() -> 1 when stdin reports readable/EOF, else 0.
tess_poll_stdin_ready:
	subq $72, %rsp
	movq $-10, %rcx
	call GetStdHandle
	movq %rax, 48(%rsp)
	movq %rax, %rcx
	call GetFileType
	cmpl $3, %eax
	je .Lstdin_pipe
	cmpl $2, %eax
	je .Lstdin_wait
	cmpl $1, %eax
	je .Lstdin_wait
	xorl %eax, %eax
	addq $72, %rsp
	ret
.Lstdin_wait:
	movq 48(%rsp), %rcx
	xorl %edx, %edx
	call WaitForSingleObject
	cmpl $0, %eax
	je .Lstdin_ready
	xorl %eax, %eax
	addq $72, %rsp
	ret
.Lstdin_pipe:
	movq 48(%rsp), %rcx
	xorl %edx, %edx
	xorl %r8d, %r8d
	xorl %r9d, %r9d
	leaq 56(%rsp), %rax
	movq %rax, 32(%rsp)
	movq $0, 40(%rsp)
	call PeekNamedPipe
	testl %eax, %eax
	je .Lstdin_ready
	movl 56(%rsp), %ecx
	testl %ecx, %ecx
	je .Lstdin_not_ready
.Lstdin_ready:
	movl $1, %eax
	addq $72, %rsp
	ret
.Lstdin_not_ready:
	xorl %eax, %eax
	addq $72, %rsp
	ret

# tess_rt_poll(fds, nfds, timeout_ms) -> number of ready entries.
# fds holds packed `{fd | POLLIN << 32}` entries; readiness is reported by
# setting bit 48 in the entry. fd 0 means stdin, fd -1 means "ignore".
	.globl tess_rt_poll
tess_rt_poll:
	subq $120, %rsp
	movq %rcx, 48(%rsp)
	movq %rdx, 56(%rsp)
	movq %r8, 64(%rsp)
.Lpoll_again:
	movq $0, 72(%rsp)
	movq $0, 80(%rsp)
.Lpoll_loop:
	movq 80(%rsp), %rax
	cmpq 56(%rsp), %rax
	jge .Lpoll_scan_done
	movq 48(%rsp), %rcx
	movq (%rcx,%rax,8), %rdx
	movq %rdx, 96(%rsp)
	movl %edx, %ecx
	cmpl $-1, %ecx
	je .Lpoll_next
	testl %ecx, %ecx
	jne .Lpoll_pipe
	call tess_poll_stdin_ready
	jmp .Lpoll_check
.Lpoll_pipe:
	xorl %edx, %edx
	xorl %r8d, %r8d
	xorl %r9d, %r9d
	leaq 104(%rsp), %rax
	movq %rax, 32(%rsp)
	movq $0, 40(%rsp)
	call PeekNamedPipe
	testl %eax, %eax
	je .Lpoll_mark
	movl 104(%rsp), %ecx
	testl %ecx, %ecx
	je .Lpoll_next
	jmp .Lpoll_mark
.Lpoll_check:
	testl %eax, %eax
	je .Lpoll_next
.Lpoll_mark:
	movq 96(%rsp), %rax
	movabsq $281474976710656, %rcx
	orq %rcx, %rax
	movq 48(%rsp), %rcx
	movq 80(%rsp), %rdx
	movq %rax, (%rcx,%rdx,8)
	movq 72(%rsp), %rax
	addq $1, %rax
	movq %rax, 72(%rsp)
.Lpoll_next:
	movq 80(%rsp), %rax
	addq $1, %rax
	movq %rax, 80(%rsp)
	jmp .Lpoll_loop
.Lpoll_scan_done:
	movq 72(%rsp), %rax
	testq %rax, %rax
	jne .Lpoll_return
	movq 64(%rsp), %rax
	testq %rax, %rax
	je .Lpoll_return
	cmpq $-1, %rax
	je .Lpoll_sleep
	subq $1, %rax
	movq %rax, 64(%rsp)
.Lpoll_sleep:
	movl $1, %ecx
	call Sleep
	jmp .Lpoll_again
.Lpoll_return:
	movq 72(%rsp), %rax
	addq $120, %rsp
	ret
