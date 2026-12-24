# Tess runtime — Linux x86-64 platform shim (v0.5 M21E).
#
# Provides the runtime state block, the anonymous mmap/munmap primitives used
# by runtime/core/mem.tess, raw read/write/exit system calls for
# runtime/core/{io,panic}.tess, the panic state/frame storage, and the file /
# process entry / error-buffer support used by runtime/core/{fs,cli}.tess.
# Written in the AT&T subset understood by the self-hosted assembler
# (`movq`/`movl`/`xorl`/`syscall`, RIP-relative `leaq`, SIB indexed `leaq`).
#
# The allocator keeps its address-sorted free list head in the first quad of
# `tess_rt_state_area`; the remaining quads are reserved for later runtime
# state. The panic state lives in a separate area so a panic can be reported
# even while the allocator is mid-operation. `tess_set_args` lives here rather
# than in start.s so a C harness can pull it from libtessrt.a without also
# pulling the `_start` definition.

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
# and the jmp_buf-sized guard buffer. The first two quads are the M21G layout;
# the guard hook/buffer are appended so ffi.tess offsets stay unchanged.
# glibc's jmp_buf is 200 bytes on x86-64; 256 is kept for headroom.
	.globl tess_ffi_state_area
tess_ffi_state_area:
	.quad 0
	.quad 0
	.quad 0
	.zero 256

# Returned by `tess_abi_last_error` when no error has been recorded.
tess_ffi_empty_string:
	.byte 0

# Returned when no error has been recorded yet.
tess_error_default_text:
	.byte 117, 110, 107, 110, 111, 119, 110, 32, 101, 114, 114, 111, 114, 0

# Process spawn helpers (M22P): `/bin/sh` path, wrapper argv pieces and the
# static argv buffers used by `tess_rt_spawn_shell` / `tess_rt_spawn_program`.
tess_proc_sh_text:
	.byte 115, 104, 0
tess_proc_dashc_text:
	.byte 45, 99, 0
tess_proc_script_text:
	.byte 101, 120, 101, 99, 32, 34, 36, 48, 34, 32, 34, 36, 64, 34, 0
tess_proc_sh_path:
	.byte 47, 98, 105, 110, 47, 115, 104, 0
tess_proc_shell_argv:
	.zero 32
tess_proc_program_argv:
	.zero 4096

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

# tess_set_args(argc, argv) -> Unit
# Stores argc/argv and derives envp as `argv + (argc + 1) * 8`. Called by the
# generated `main` wrapper; `_start` passes the kernel stack values along.
	.globl tess_set_args
	.type tess_set_args, @function
tess_set_args:
	leaq tess_cli_state_area(%rip), %rax
	movq %rdi, (%rax)
	movq %rsi, 8(%rax)
	leaq 8(%rsi,%rdi,8), %rdx
	movq %rdx, 16(%rax)
	ret

	.globl tess_rt_argc
	.type tess_rt_argc, @function
tess_rt_argc:
	leaq tess_cli_state_area(%rip), %rax
	movq (%rax), %rax
	ret

	.globl tess_rt_argv
	.type tess_rt_argv, @function
tess_rt_argv:
	leaq tess_cli_state_area(%rip), %rax
	movq 8(%rax), %rax
	ret

	.globl tess_rt_envp
	.type tess_rt_envp, @function
tess_rt_envp:
	leaq tess_cli_state_area(%rip), %rax
	movq 16(%rax), %rax
	ret

# tess_rt_ffi_state() -> address of the FFI state area.
	.globl tess_rt_ffi_state
	.type tess_rt_ffi_state, @function
tess_rt_ffi_state:
	leaq tess_ffi_state_area(%rip), %rax
	ret

# tess_rt_ffi_guard_active() -> 1 while a C ABI wrapper has armed the guard.
	.globl tess_rt_ffi_guard_active
	.type tess_rt_ffi_guard_active, @function
tess_rt_ffi_guard_active:
	leaq tess_ffi_state_area(%rip), %rax
	movq 8(%rax), %rax
	ret

# tess_rt_ffi_guard_jump(): called by panic.tess after recording the guard
# error. When armed, clear the flag and jump through the hook installed by
# `ffi_guard.o`; otherwise return so the normal panic report runs. This unit
# stays libc-free: the longjmp thunk lives in the separately pulled member.
	.globl tess_rt_ffi_guard_jump
	.type tess_rt_ffi_guard_jump, @function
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
	call *%rcx
.Ltess_ffi_guard_jump_done:
	ret

# The 16-byte C ABI views below return {data, len} in rax:rdx (SysV), which the
# internal Tess ABI (hidden sret pointer) cannot express. They only read the
# layouts shared with runtime.c and never allocate.

# tess_abi_last_error() -> {TessStr *error->data, error->len}; empty when unset.
	.globl tess_abi_last_error
	.type tess_abi_last_error, @function
tess_abi_last_error:
	leaq tess_ffi_state_area(%rip), %rcx
	movq (%rcx), %rax
	testq %rax, %rax
	je .Ltess_abi_last_error_empty
	movq 8(%rax), %rdx
	movq 16(%rax), %rax
	ret
.Ltess_abi_last_error_empty:
	leaq tess_ffi_empty_string(%rip), %rax
	xorl %edx, %edx
	ret

# tess_abi_string_view(TessStr *s) -> {s->data, s->len}, or {NULL, 0}.
	.globl tess_abi_string_view
	.type tess_abi_string_view, @function
tess_abi_string_view:
	testq %rdi, %rdi
	je .Ltess_abi_string_view_null
	movq 8(%rdi), %rdx
	movq 16(%rdi), %rax
	ret
.Ltess_abi_string_view_null:
	xorq %rax, %rax
	xorq %rdx, %rdx
	ret

# tess_abi_array_view(TessArray *a) -> {a->data, a->len}, or {NULL, 0}.
	.globl tess_abi_array_view
	.type tess_abi_array_view, @function
tess_abi_array_view:
	testq %rdi, %rdi
	je .Ltess_abi_array_view_null
	movq (%rdi), %rdx
	movq 8(%rdi), %rax
	ret
.Ltess_abi_array_view_null:
	xorq %rax, %rax
	xorq %rdx, %rdx
	ret

# tess_rt_error_buffer() -> address of the 512-byte last-error buffer.
	.globl tess_rt_error_buffer
	.type tess_rt_error_buffer, @function
tess_rt_error_buffer:
	leaq tess_error_area(%rip), %rax
	ret

# tess_rt_error_default() -> address of the "unknown error" C string.
	.globl tess_rt_error_default
	.type tess_rt_error_default, @function
tess_rt_error_default:
	leaq tess_error_default_text(%rip), %rax
	ret

# tess_rt_open(path, flags) -> fd, or a negative errno on failure.
# Mode 0666 is only consulted with O_CREAT and is subject to the process umask.
	.globl tess_rt_open
	.type tess_rt_open, @function
tess_rt_open:
	movl $2, %eax
	movl $438, %edx
	syscall
	ret

# tess_rt_close(fd) -> 0, or a negative errno on failure.
	.globl tess_rt_close
	.type tess_rt_close, @function
tess_rt_close:
	movl $3, %eax
	syscall
	ret

# tess_rt_lseek(fd, offset, whence) -> new offset, or a negative errno.
	.globl tess_rt_lseek
	.type tess_rt_lseek, @function
tess_rt_lseek:
	movl $8, %eax
	syscall
	ret

# tess_rt_unlink(path) -> 0, or a negative errno on failure.
	.globl tess_rt_unlink
	.type tess_rt_unlink, @function
tess_rt_unlink:
	movl $87, %eax
	syscall
	ret

# tess_rt_rmdir(path) -> 0, or a negative errno on failure.
	.globl tess_rt_rmdir
	.type tess_rt_rmdir, @function
tess_rt_rmdir:
	movl $84, %eax
	syscall
	ret

# tess_rt_mkdir(path) -> 0, or a negative errno on failure.
# Mode 0755 is subject to the process umask.
	.globl tess_rt_mkdir
	.type tess_rt_mkdir, @function
tess_rt_mkdir:
	movl $83, %eax
	movl $493, %esi
	syscall
	ret

# tess_rt_getdents64(fd, buffer, length) -> bytes written, 0 at end, or a
# negative errno on failure.
	.globl tess_rt_getdents64
	.type tess_rt_getdents64, @function
tess_rt_getdents64:
	movl $217, %eax
	syscall
	ret

# tess_rt_pipe(fds) -> 0, or a negative errno on failure.
# `pipe(2)` writes two int32 descriptors; widen them to the two 64-bit slots
# expected by runtime/core/process.tess.
	.globl tess_rt_pipe
	.type tess_rt_pipe, @function
tess_rt_pipe:
	movl $22, %eax
	syscall
	testq %rax, %rax
	jne .Ltess_pipe_done
	# Read both int32 descriptors before widening: writing the first 8-byte
	# slot would otherwise clobber the second descriptor at offset 4.
	movl (%rdi), %eax
	movslq %eax, %rax
	movl 4(%rdi), %ecx
	movslq %ecx, %rcx
	movq %rax, (%rdi)
	movq %rcx, 8(%rdi)
	xorl %eax, %eax
.Ltess_pipe_done:
	ret

# tess_rt_shell_quote_char() -> 39 (`'` on POSIX).
	.globl tess_rt_shell_quote_char
	.type tess_rt_shell_quote_char, @function
tess_rt_shell_quote_char:
	movl $39, %eax
	ret

# tess_rt_set_noinherit(handle) -> 0. POSIX descriptors do not cross execve.
	.globl tess_rt_set_noinherit
	.type tess_rt_set_noinherit, @function
tess_rt_set_noinherit:
	xorl %eax, %eax
	ret

# tess_rt_spawn_shell(command, stdin, stdout, stderr) -> pid or negative errno.
# Runs `/bin/sh -c <command>`; the command string is already quoted by
# runtime/core/process.tess with the POSIX quote style.
	.globl tess_rt_spawn_shell
	.type tess_rt_spawn_shell, @function
tess_rt_spawn_shell:
	movq %rcx, %r9
	movq %rdx, %r8
	movq %rsi, %rdx
	leaq tess_proc_shell_argv(%rip), %rax
	leaq tess_proc_sh_text(%rip), %rcx
	movq %rcx, (%rax)
	leaq tess_proc_dashc_text(%rip), %rcx
	movq %rcx, 8(%rax)
	movq %rdi, 16(%rax)
	movq $0, 24(%rax)
	movq %rax, %rcx
	jmp tess_rt_spawn_common

# tess_rt_spawn_program(argv, stdin, stdout, stderr) -> pid or negative errno.
# Wraps the NUL-terminated argv vector in
# `sh -c 'exec "$0" "$@"' <program> <args...>` so PATH lookup and argv layout
# match `execvp`.
	.globl tess_rt_spawn_program
	.type tess_rt_spawn_program, @function
tess_rt_spawn_program:
	pushq %rbx
	pushq %r12
	pushq %r13
	pushq %r14
	pushq %r15
	# SysV arguments: rdi=argv, rsi=stdin, rdx=stdout, rcx=stderr.
	movq %rdi, %rbx
	movq %rsi, %r12
	movq %rdx, %r13
	movq %rcx, %r14
	xorl %r15d, %r15d
.Ltess_spawn_count:
	movq (%rbx,%r15,8), %rax
	testq %rax, %rax
	je .Ltess_spawn_counted
	addq $1, %r15
	cmpq $508, %r15
	jg .Ltess_spawn_toobig
	jmp .Ltess_spawn_count
.Ltess_spawn_counted:
	leaq tess_proc_program_argv(%rip), %r8
	leaq tess_proc_sh_text(%rip), %rax
	movq %rax, (%r8)
	leaq tess_proc_dashc_text(%rip), %rax
	movq %rax, 8(%r8)
	leaq tess_proc_script_text(%rip), %rax
	movq %rax, 16(%r8)
	xorl %eax, %eax
.Ltess_spawn_copy:
	cmpq %r15, %rax
	jge .Ltess_spawn_copied
	movq (%rbx,%rax,8), %rcx
	movq %rcx, 24(%r8,%rax,8)
	addq $1, %rax
	jmp .Ltess_spawn_copy
.Ltess_spawn_copied:
	movq $0, 24(%r8,%r15,8)
	movq %r8, %rcx
	movq %r12, %rdx
	movq %r13, %r8
	movq %r14, %r9
	popq %r15
	popq %r14
	popq %r13
	popq %r12
	popq %rbx
	jmp tess_rt_spawn_common
.Ltess_spawn_toobig:
	movq $-7, %rax
	popq %r15
	popq %r14
	popq %r13
	popq %r12
	popq %rbx
	ret

# tess_rt_spawn_common(argv, stdin, stdout, stderr) -> pid or negative errno.
# Forks; the child dups the three std descriptors (negative values inherit),
# closes every descriptor above 2 and execs `/bin/sh`. The parent returns the
# child pid; the child only returns here if execve fails, exiting 127.
tess_rt_spawn_common:
	pushq %rbx
	pushq %r12
	pushq %r13
	pushq %r14
	pushq %r15
	movq %rcx, %rbx
	movq %rdx, %r12
	movq %r8, %r13
	movq %r9, %r14
	call tess_rt_envp
	movq %rax, %r15
	movl $57, %eax
	syscall
	testq %rax, %rax
	jne .Ltess_spawn_parent
	movq %r12, %rdi
	testq %rdi, %rdi
	js .Ltess_spawn_no_stdin
	xorl %esi, %esi
	movl $33, %eax
	syscall
.Ltess_spawn_no_stdin:
	movq %r13, %rdi
	testq %rdi, %rdi
	js .Ltess_spawn_no_stdout
	movl $1, %esi
	movl $33, %eax
	syscall
.Ltess_spawn_no_stdout:
	movq %r14, %rdi
	testq %rdi, %rdi
	js .Ltess_spawn_no_stderr
	movl $2, %esi
	movl $33, %eax
	syscall
.Ltess_spawn_no_stderr:
	movl $3, %edi
.Ltess_spawn_close:
	movl $3, %eax
	syscall
	addl $1, %edi
	cmpl $256, %edi
	jl .Ltess_spawn_close
	leaq tess_proc_sh_path(%rip), %rdi
	movq %rbx, %rsi
	movq %r15, %rdx
	movl $59, %eax
	syscall
	movl $127, %edi
	movl $60, %eax
	syscall
.Ltess_spawn_parent:
	popq %r15
	popq %r14
	popq %r13
	popq %r12
	popq %rbx
	ret

# tess_rt_fork() -> child pid in the parent, 0 in the child, or negated errno.
	.globl tess_rt_fork
	.type tess_rt_fork, @function
tess_rt_fork:
	movl $57, %eax
	syscall
	ret

# tess_rt_dup2(oldfd, newfd) -> newfd, or a negative errno on failure.
	.globl tess_rt_dup2
	.type tess_rt_dup2, @function
tess_rt_dup2:
	movl $33, %eax
	syscall
	ret

# tess_rt_execve(path, argv, envp) -> only returns on failure (negated errno).
	.globl tess_rt_execve
	.type tess_rt_execve, @function
tess_rt_execve:
	movl $59, %eax
	syscall
	ret

# tess_rt_wait4(pid, status, options, rusage) -> pid or a negative errno.
	.globl tess_rt_wait4
	.type tess_rt_wait4, @function
tess_rt_wait4:
	# Syscall ABI takes the fourth argument in r10, not the C ABI's rcx.
	movq %rcx, %r10
	movl $61, %eax
	syscall
	ret

# tess_rt_poll(fds, nfds, timeout_ms) -> ready count or a negative errno.
	.globl tess_rt_poll
	.type tess_rt_poll, @function
tess_rt_poll:
	movl $7, %eax
	syscall
	ret
