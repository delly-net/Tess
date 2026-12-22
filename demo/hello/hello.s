	.text
	.section .rodata
.Ltess_strdata0:
	.byte 72, 101, 108, 108, 111, 44, 32, 84, 101, 115, 115, 33
	.data
	.p2align 3
.Ltess_str0:
	.quad 0x7fffffffffffffff
	.quad 12
	.quad .Ltess_strdata0
	.section .rodata
.Ltess_srcfile:
	.byte 104, 101, 108, 108, 111, 46, 116, 101, 115, 115, 0
.Ltess_frame0:
	.byte 109, 97, 105, 110, 0
	.text
	.type tess_fn_main, @function
tess_fn_main:
	pushq %rbp
	movq %rsp, %rbp
	subq $32, %rsp
	movq %rdi, -8(%rbp)
	movq %rsi, -16(%rbp)
	leaq tess_panic_state_area(%rip), %rax
	movq 32(%rax), %rcx
	cmpq $64, %rcx
	jae .Ltess_fn_main_frame_push_1
	leaq tess_panic_frame_names(%rip), %rdx
	leaq .Ltess_frame0(%rip), %r8
	movq %r8, (%rdx, %rcx, 8)
	leaq tess_panic_frame_lines(%rip), %rdx
	movl $1, %r8d
	movq %r8, (%rdx, %rcx, 8)
	addq $1, %rcx
	movq %rcx, 32(%rax)
.Ltess_fn_main_frame_push_1:
.Ltess_fn_main_bb0:
	leaq .Ltess_str0(%rip), %rax
	movq %rax, -24(%rbp)
	subq $32, %rsp
	movq -24(%rbp), %rax
	movq %rax, %rcx
	call tess_print
	addq $32, %rsp
	xorl %eax, %eax
	movq %rax, -32(%rbp)
	leaq tess_panic_state_area(%rip), %rax
	movq 32(%rax), %rcx
	testq %rcx, %rcx
	je .Ltess_fn_main_frame_pop_2
	subq $1, %rcx
	movq %rcx, 32(%rax)
.Ltess_fn_main_frame_pop_2:
	jmp .Ltess_fn_main_ret
.Ltess_fn_main_ret:
	movq -8(%rbp), %rdi
	movq -16(%rbp), %rsi
	leave
	ret
	.text
	.globl main
	.type main, @function
main:
	pushq %rbp
	movq %rsp, %rbp
	subq $48, %rsp
	call tess_set_args
	call tess_fn_main
	xorl %ecx, %ecx
	call tess_exit
	leave
	ret
	.section .note.GNU-stack,"",@progbits
