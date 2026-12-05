# Tess runtime — Windows x86-64 plugin loader shim (v0.5 M22R).
#
# The Windows counterpart of `runtime/platform/linux/plugin_os.s`. It is
# archived as `plugin_os.obj`; `plugin.obj` references its symbols, so only
# programs that use the plugin runtime pull it in. Pure programs never
# reference `tess_plugin_*` and keep the smaller archive path.
#
# kernel32 supplies the loader primitives: `LoadLibraryW` / `GetProcAddress`
# for handles and symbols, `GetLastError` + `FormatMessageW`/`WideCharToMultiByte` for the loader
# diagnostic, and `MultiByteToWideChar` for the UTF-8 -> UTF-16 path
# conversion. `FreeLibrary` is deliberately not called, matching the Linux
# shim's decision not to `dlclose` (plugin handles live until process exit).
#
# Tess has no function-pointer type, so the loaded ``tess_abi_version`` /
# ``tess_abi_info`` / ``tess_abi_last_error`` functions are invoked here. The
# 16-byte C ABI views use the Win64 hidden sret pointer (`rcx`), the same
# convention as the M22Q cdylib wrappers; `tess_rt_plugin_call_info` copies
# the view into the caller's scratch area.
#
# Calling convention: Win64. Integer arguments arrive in rcx/rdx/r8/r9 with 32
# bytes of shadow space before every call; the stack is 16-byte aligned at
# each `call`. The helpers are not marked `.type X, @function` because they do
# not follow the `push rbp; mov rbp, rsp; sub rsp,N` shape the COFF `.pdata`
# writer models.

	.data
	.p2align 3

# Plugin state:
#   +0  handle list head (path-cached, prepended)
#   +8  error code (0 when unset)
#   +16 error message TessStr pointer
tess_plugin_state_area:
	.quad 0
	.quad 0
	.quad 0

# SHA-256 round constants K[0..63].
tess_sha256_k:
	.quad 1116352408
	.quad 1899447441
	.quad 3049323471
	.quad 3921009573
	.quad 961987163
	.quad 1508970993
	.quad 2453635748
	.quad 2870763221
	.quad 3624381080
	.quad 310598401
	.quad 607225278
	.quad 1426881987
	.quad 1925078388
	.quad 2162078206
	.quad 2614888103
	.quad 3248222580
	.quad 3835390401
	.quad 4022224774
	.quad 264347078
	.quad 604807628
	.quad 770255983
	.quad 1249150122
	.quad 1555081692
	.quad 1996064986
	.quad 2554220882
	.quad 2821834349
	.quad 2952996808
	.quad 3210313671
	.quad 3336571891
	.quad 3584528711
	.quad 113926993
	.quad 338241895
	.quad 666307205
	.quad 773529912
	.quad 1294757372
	.quad 1396182291
	.quad 1695183700
	.quad 1986661051
	.quad 2177026350
	.quad 2456956037
	.quad 2730485921
	.quad 2820302411
	.quad 3259730800
	.quad 3345764771
	.quad 3516065817
	.quad 3600352804
	.quad 4094571909
	.quad 275423344
	.quad 430227734
	.quad 506948616
	.quad 659060556
	.quad 883997877
	.quad 958139571
	.quad 1322822218
	.quad 1537002063
	.quad 1747873779
	.quad 1955562222
	.quad 2024104815
	.quad 2227730452
	.quad 2361852424
	.quad 2428436474
	.quad 2756734187
	.quad 3204031479
	.quad 3329325298

# GetProcAddress names, NUL-terminated ASCII.
tess_plugin_name_abi_version:
	.byte 116, 101, 115, 115, 95, 97, 98, 105, 95, 118, 101, 114, 115, 105, 111, 110, 0
tess_plugin_name_abi_info:
	.byte 116, 101, 115, 115, 95, 97, 98, 105, 95, 105, 110, 102, 111, 0
tess_plugin_name_abi_last_error:
	.byte 116, 101, 115, 115, 95, 97, 98, 105, 95, 108, 97, 115, 116, 95, 101, 114, 114, 111, 114, 0

# Fallback text when FormatMessageW cannot describe the Win32 error.
tess_plugin_error_fallback:
	.byte 76, 111, 97, 100, 76, 105, 98, 114, 97, 114, 121, 87, 32, 102, 97, 105, 108, 101, 100, 0

# UTF-16 path buffer (4096 code units), UTF-16 error message buffer (1024
# units) and the UTF-8 error message returned by `tess_rt_plugin_os_error`.
tess_plugin_wide_buffer:
	.zero 8192
tess_plugin_error_wide:
	.zero 2048
tess_plugin_error_buffer:
	.zero 1024

	.text

# tess_rt_plugin_state() -> address of the plugin state block.
	.globl tess_rt_plugin_state
tess_rt_plugin_state:
	leaq tess_plugin_state_area(%rip), %rax
	ret

# tess_rt_sha256_k() -> address of the 64-entry round-constant table.
	.globl tess_rt_sha256_k
tess_rt_sha256_k:
	leaq tess_sha256_k(%rip), %rax
	ret

# tess_rt_plugin_os_open(rcx = UTF-8 path) -> rax = HMODULE, or 0.
# The path is widened with MultiByteToWideChar(CP_UTF8) into a static buffer;
# overload failures leave GetLastError set for `tess_rt_plugin_os_error`.
	.globl tess_rt_plugin_os_open
tess_rt_plugin_os_open:
	subq $56, %rsp
	movq %rcx, %r8
	movl $65001, %ecx
	xorl %edx, %edx
	movq $-1, %r9
	leaq tess_plugin_wide_buffer(%rip), %rax
	movq %rax, 32(%rsp)
	movq $4096, 40(%rsp)
	call MultiByteToWideChar
	testl %eax, %eax
	je .Ltess_plugin_open_fail
	leaq tess_plugin_wide_buffer(%rip), %rcx
	call LoadLibraryW
	addq $56, %rsp
	ret
.Ltess_plugin_open_fail:
	xorl %eax, %eax
	addq $56, %rsp
	ret

# tess_rt_plugin_os_symbol(rcx = handle, rdx = name) -> rax = FARPROC, or 0.
	.globl tess_rt_plugin_os_symbol
tess_rt_plugin_os_symbol:
	subq $40, %rsp
	call GetProcAddress
	addq $40, %rsp
	ret

# tess_rt_plugin_os_error() -> rax = NUL-terminated UTF-8 text for the last
# Win32 error (FormatMessageW + WideCharToMultiByte), or the fallback text.
# Tess strings are UTF-8, so the UTF-16 system message is converted instead of
# exposing the ANSI code page bytes.
	.globl tess_rt_plugin_os_error
tess_rt_plugin_os_error:
	subq $72, %rsp
	call GetLastError
	movl %eax, %r8d
	movl $4608, %ecx
	xorl %edx, %edx
	xorl %r9d, %r9d
	leaq tess_plugin_error_wide(%rip), %rax
	movq %rax, 32(%rsp)
	movq $1024, 40(%rsp)
	call FormatMessageW
	testl %eax, %eax
	je .Ltess_plugin_error_fallback
	movl $65001, %ecx
	xorl %edx, %edx
	leaq tess_plugin_error_wide(%rip), %r8
	movl $-1, %r9d
	leaq tess_plugin_error_buffer(%rip), %rax
	movq %rax, 32(%rsp)
	movq $511, 40(%rsp)
	movq $0, 48(%rsp)
	movq $0, 56(%rsp)
	call WideCharToMultiByte
	testl %eax, %eax
	je .Ltess_plugin_error_fallback
	leaq tess_plugin_error_buffer(%rip), %rax
	addq $72, %rsp
	ret
.Ltess_plugin_error_fallback:
	leaq tess_plugin_error_fallback(%rip), %rax
	addq $72, %rsp
	ret

# tess_rt_plugin_call_version(rcx = handle) -> u32 version, or -1 when the
# symbol is missing.
	.globl tess_rt_plugin_call_version
tess_rt_plugin_call_version:
	pushq %rbx
	subq $32, %rsp
	movq %rcx, %rbx
	leaq tess_plugin_name_abi_version(%rip), %rdx
	call GetProcAddress
	testq %rax, %rax
	je .Ltess_plugin_version_missing
	call *%rax
	movl %eax, %eax
	addq $32, %rsp
	popq %rbx
	ret
.Ltess_plugin_version_missing:
	movq $-1, %rax
	addq $32, %rsp
	popq %rbx
	ret

# tess_rt_plugin_call_info(rcx = handle, rdx = out) -> 1 on success. The
# plugin's `tess_abi_info` writes its 16-byte view through the Win64 sret
# pointer (rcx); the bytes are copied into `out`.
	.globl tess_rt_plugin_call_info
tess_rt_plugin_call_info:
	pushq %rbx
	pushq %r12
	subq $56, %rsp
	movq %rcx, %rbx
	movq %rdx, %r12
	leaq tess_plugin_name_abi_info(%rip), %rdx
	call GetProcAddress
	testq %rax, %rax
	je .Ltess_plugin_info_missing
	leaq 32(%rsp), %rcx
	call *%rax
	movq 32(%rsp), %rax
	movq %rax, 0(%r12)
	movq 40(%rsp), %rax
	movq %rax, 8(%r12)
	movq $1, %rax
	addq $56, %rsp
	popq %r12
	popq %rbx
	ret
.Ltess_plugin_info_missing:
	xorl %eax, %eax
	addq $56, %rsp
	popq %r12
	popq %rbx
	ret

# tess_rt_plugin_call_last_error(rcx = handle, rdx = out) -> 1 on success;
# same view convention as `tess_rt_plugin_call_info`.
	.globl tess_rt_plugin_call_last_error
tess_rt_plugin_call_last_error:
	pushq %rbx
	pushq %r12
	subq $56, %rsp
	movq %rcx, %rbx
	movq %rdx, %r12
	leaq tess_plugin_name_abi_last_error(%rip), %rdx
	call GetProcAddress
	testq %rax, %rax
	je .Ltess_plugin_last_error_missing
	leaq 32(%rsp), %rcx
	call *%rax
	movq 32(%rsp), %rax
	movq %rax, 0(%r12)
	movq 40(%rsp), %rax
	movq %rax, 8(%r12)
	movq $1, %rax
	addq $56, %rsp
	popq %r12
	popq %rbx
	ret
.Ltess_plugin_last_error_missing:
	xorl %eax, %eax
	addq $56, %rsp
	popq %r12
	popq %rbx
	ret
