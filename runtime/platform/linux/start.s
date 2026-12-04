# Tess runtime — Linux x86-64 process entry shim (v0.5 M22A/M21D).
#
# `tess-link` produces a static ET_EXEC with no CRT, so the runtime archive
# supplies `_start` plus the two symbols referenced by the generated `main`
# wrapper. Only the AT&T subset understood by the self-hosted assembler is used
# (including the M22A `syscall` instruction).
#
# `tess_set_json_errors` is exported by runtime/core/panic.tess since M21D, so
# it is no longer stubbed here.

	.text
	.globl _start
	.type _start, @function
_start:
	xorq %rbp, %rbp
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

	.globl tess_set_args
	.type tess_set_args, @function
tess_set_args:
	ret
