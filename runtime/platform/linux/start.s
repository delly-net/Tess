# Tess runtime — Linux x86-64 process entry shim (v0.5 M21E).
#
# `tess-link` produces a static ET_EXEC with no CRT, so the runtime archive
# supplies `_start` plus `tess_exit`. Only the AT&T subset understood by the
# self-hosted assembler is used (including the M22A `syscall` instruction).
#
# The kernel enters at `_start` with `rsp` pointing at `argc`, followed by the
# `argv` pointer array. Since M21E those are forwarded to `main` per the SysV
# ABI so the generated wrapper can call `tess_set_args` (provided by shim.s).
# `tess_set_json_errors` is exported by runtime/core/panic.tess since M21D.

	.text
	.globl _start
	.type _start, @function
_start:
	xorq %rbp, %rbp
	movq (%rsp), %rdi
	leaq 8(%rsp), %rsi
	andq $-16, %rsp
	call main
	xorl %edi, %edi
	call tess_exit
	ud2

	.globl tess_exit
	.type tess_exit, @function
tess_exit:
	# exit_group(edi); status is already in edi per the SysV ABI.
	movl $231, %eax
	syscall
	ud2
