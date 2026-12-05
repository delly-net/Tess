# Tess runtime — Windows x86-64 platform shim (v0.5 M22O).
#
# Provides the runtime state block, the VirtualAlloc/VirtualFree primitives used
# by runtime/core/mem.tess, raw console/file I/O through kernel32, the
# filesystem primitives used by runtime/core/fs.tess, process exit, the panic
# state/frame storage and the CLI state. Written in the AT&T subset understood
# by the self-hosted assembler and follows the Win64 calling convention:
# integer arguments in rcx/rdx/r8/r9, 32 bytes of shadow space before every
# call, 16-byte stack alignment at each `call`.
#
# The functions are deliberately not marked `.type X, @function`: the COFF
# writer would emit `.pdata` unwind records for the `push rbp; mov rbp,rsp;
# sub rsp,N` shape, which these hand-written leaf helpers do not follow.
#
# Scope (M22O): allocator state, console/file-descriptor I/O, filesystem
# (open/close/seek/read/write/unlink/rmdir/getdents64 through the W API with
# UTF-8 ↔ UTF-16 conversion), exit, command-line state and the FFI state block.
# Process and plugin primitives are not provided on Windows yet; programs that
# reference them fail closed at link time.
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

# tess_rt_write(fd, buffer, length) -> bytes written, or a negative errno.
# fds 1 and 2 map to STD_OUTPUT_HANDLE (-11) and STD_ERROR_HANDLE (-12); any
# other value is a Win32 file HANDLE returned by tess_rt_open.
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
	movq 64(%rsp), %rax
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
	movq 64(%rsp), %rax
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
	movq 64(%rsp), %rax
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
