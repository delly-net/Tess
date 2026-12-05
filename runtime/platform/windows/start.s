# Tess runtime — Windows x86-64 process entry shim (v0.5 M22M).
#
# `tess-link` produces a PE32+ image with no CRT, so the runtime archive
# supplies `_start`. The entry point receives no arguments from the loader;
# `GetCommandLineA` provides the raw command line, which this file parses into
# a NUL-terminated argv array (double quotes group tokens) and forwards to the
# generated `main` with the Win64 convention (`rcx = argc`, `rdx = argv`).
#
# Only the AT&T subset understood by the self-hosted assembler is used. The
# helpers are not marked `.type X, @function` on purpose: they do not follow
# the `push rbp; mov rbp, rsp; sub rsp,N` shape the COFF `.pdata` writer
# models. Arguments are ANSI bytes (GetCommandLineA); non-ASCII command lines
# depend on the active code page, a documented M22M boundary.

	.text
	.globl _start
_start:
	subq $48, %rsp
	andq $-16, %rsp
	call tess_win_build_argv
	movl %eax, %ecx
	call main
	xorl %ecx, %ecx
	call ExitProcess
	ud2

# tess_win_build_argv() -> rax = argc, rdx = argv
# Tokens are copied into a fixed 64 KiB buffer; at most 511 arguments plus the
# NULL terminator are recorded.
tess_win_build_argv:
	pushq %rsi
	pushq %rdi
	subq $40, %rsp
	call GetCommandLineA
	movq %rax, %rsi
	leaq tess_win_argv_ptrs(%rip), %rdi
	leaq tess_win_cmdline_copy(%rip), %r8
	xorl %ecx, %ecx
.Ltess_win_argv_outer:
.Ltess_win_argv_skip:
	movzbl (%rsi), %eax
	testl %eax, %eax
	je .Ltess_win_argv_done
	cmpl $32, %eax
	je .Ltess_win_argv_skip_one
	cmpl $9, %eax
	jne .Ltess_win_argv_token
.Ltess_win_argv_skip_one:
	addq $1, %rsi
	jmp .Ltess_win_argv_skip
.Ltess_win_argv_token:
	cmpq $511, %rcx
	jae .Ltess_win_argv_done
	movq %r8, (%rdi)
	addq $8, %rdi
	addq $1, %rcx
	xorl %r9d, %r9d
.Ltess_win_argv_char:
	movzbl (%rsi), %eax
	testl %eax, %eax
	je .Ltess_win_argv_end_token
	cmpl $34, %eax
	jne .Ltess_win_argv_not_quote
	xorl $1, %r9d
	addq $1, %rsi
	jmp .Ltess_win_argv_char
.Ltess_win_argv_not_quote:
	testl %r9d, %r9d
	jne .Ltess_win_argv_copy
	cmpl $32, %eax
	je .Ltess_win_argv_end_token
	cmpl $9, %eax
	je .Ltess_win_argv_end_token
.Ltess_win_argv_copy:
	movb %al, (%r8)
	addq $1, %r8
	addq $1, %rsi
	jmp .Ltess_win_argv_char
.Ltess_win_argv_end_token:
	xorl %eax, %eax
	movb %al, (%r8)
	addq $1, %r8
	jmp .Ltess_win_argv_outer
.Ltess_win_argv_done:
	movq $0, (%rdi)
	leaq tess_win_argv_ptrs(%rip), %rdx
	movq %rcx, %rax
	addq $40, %rsp
	popq %rdi
	popq %rsi
	ret

	.data
	.p2align 3
tess_win_argv_ptrs:
	.zero 4096
tess_win_cmdline_copy:
	.zero 65536
