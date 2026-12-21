# Tess runtime — Linux x86-64 plugin loader shim (v0.5 M21I).
#
# This is the only runtime member that references libc (`dlopen`/`dlsym`/
# `dlerror`). It is archived as `plugin_os.o`; `plugin.o` references its
# symbols, so only programs that use the plugin runtime pull it in. Pure
# programs never reference `tess_plugin_*`, so they stay libc-free just like
# they do with `ffi_guard.o`.
#
# Tess has no function-pointer type, so the dlsym'd ``tess_abi_version`` /
# ``tess_abi_info`` / ``tess_abi_last_error`` functions are invoked here.
# The 16-byte C ABI views are also returned here in SysV `rax:rdx` because the
# internal Tess ABI returns aggregates through a hidden sret pointer.
#
# Known boundary: `tess-link` currently only performs static ELF linking and
# does not emit dynamic imports (M22 follow-up). Linking a plugin-enabled
# executable with `tessrc link` therefore reports undefined `dlopen`; the
# default `as`/`cc` path and the C probes resolve it through libc.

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

# SHA-256 round constants K[0..63] (big-endian u32 values stored as quads).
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

# dlsym names, NUL-terminated.
tess_name_abi_version:
	.byte 116, 101, 115, 115, 95, 97, 98, 105, 95, 118, 101, 114, 115, 105, 111, 110, 0
tess_name_abi_info:
	.byte 116, 101, 115, 115, 95, 97, 98, 105, 95, 105, 110, 102, 111, 0
tess_name_abi_last_error:
	.byte 116, 101, 115, 115, 95, 97, 98, 105, 95, 108, 97, 115, 116, 95, 101, 114, 114, 111, 114, 0

	.text

# tess_rt_plugin_state() -> address of the plugin state block.
	.globl tess_rt_plugin_state
	.type tess_rt_plugin_state, @function
tess_rt_plugin_state:
	leaq tess_plugin_state_area(%rip), %rax
	ret

# tess_rt_sha256_k() -> address of the 64-entry round-constant table.
	.globl tess_rt_sha256_k
	.type tess_rt_sha256_k, @function
tess_rt_sha256_k:
	leaq tess_sha256_k(%rip), %rax
	ret

# tess_rt_plugin_os_open(path) -> dlopen(path, RTLD_NOW | RTLD_LOCAL).
	.globl tess_rt_plugin_os_open
	.type tess_rt_plugin_os_open, @function
tess_rt_plugin_os_open:
	movl $2, %esi
	subq $8, %rsp
	call dlopen
	addq $8, %rsp
	ret

# tess_rt_plugin_os_symbol(handle, name) -> dlsym(handle, name).
	.globl tess_rt_plugin_os_symbol
	.type tess_rt_plugin_os_symbol, @function
tess_rt_plugin_os_symbol:
	subq $8, %rsp
	call dlsym
	addq $8, %rsp
	ret

# tess_rt_plugin_os_error() -> dlerror() (NULL when no error is pending).
	.globl tess_rt_plugin_os_error
	.type tess_rt_plugin_os_error, @function
tess_rt_plugin_os_error:
	subq $8, %rsp
	call dlerror
	addq $8, %rsp
	ret

# tess_rt_plugin_call_version(handle) -> u32 version, or -1 when the symbol
# is missing.
	.globl tess_rt_plugin_call_version
	.type tess_rt_plugin_call_version, @function
tess_rt_plugin_call_version:
	pushq %rbx
	movq %rdi, %rbx
	leaq tess_name_abi_version(%rip), %rsi
	call dlsym
	testq %rax, %rax
	je .Lplugin_version_missing
	call *%rax
	movl %eax, %eax
	popq %rbx
	ret
.Lplugin_version_missing:
	movq $-1, %rax
	popq %rbx
	ret

# tess_rt_plugin_call_info(handle, out) -> 1 on success. Writes the 16-byte
# TessStrView returned in rax:rdx to `out`; returns 0 when the symbol is
# missing.
	.globl tess_rt_plugin_call_info
	.type tess_rt_plugin_call_info, @function
tess_rt_plugin_call_info:
	pushq %rbx
	pushq %r12
	subq $8, %rsp
	movq %rdi, %rbx
	movq %rsi, %r12
	leaq tess_name_abi_info(%rip), %rsi
	call dlsym
	testq %rax, %rax
	je .Lplugin_info_missing
	call *%rax
	movq %rax, (%r12)
	movq %rdx, 8(%r12)
	movq $1, %rax
	addq $8, %rsp
	popq %r12
	popq %rbx
	ret
.Lplugin_info_missing:
	xorl %eax, %eax
	addq $8, %rsp
	popq %r12
	popq %rbx
	ret

# tess_rt_plugin_call_last_error(handle, out) -> 1 on success; same view
# convention as tess_rt_plugin_call_info.
	.globl tess_rt_plugin_call_last_error
	.type tess_rt_plugin_call_last_error, @function
tess_rt_plugin_call_last_error:
	pushq %rbx
	pushq %r12
	subq $8, %rsp
	movq %rdi, %rbx
	movq %rsi, %r12
	leaq tess_name_abi_last_error(%rip), %rsi
	call dlsym
	testq %rax, %rax
	je .Lplugin_last_error_missing
	call *%rax
	movq %rax, (%r12)
	movq %rdx, 8(%r12)
	movq $1, %rax
	addq $8, %rsp
	popq %r12
	popq %rbx
	ret
.Lplugin_last_error_missing:
	xorl %eax, %eax
	addq $8, %rsp
	popq %r12
	popq %rbx
	ret

# tess_plugin_string_view(TessStr *s) -> {data, len} in rax:rdx.
	.globl tess_plugin_string_view
	.type tess_plugin_string_view, @function
tess_plugin_string_view:
	testq %rdi, %rdi
	je .Lplugin_string_view_empty
	movq 16(%rdi), %rax
	movq 8(%rdi), %rdx
	ret
.Lplugin_string_view_empty:
	xorl %eax, %eax
	xorl %edx, %edx
	ret

# tess_plugin_array_view(TessArray *a) -> {data, len} in rax:rdx.
	.globl tess_plugin_array_view
	.type tess_plugin_array_view, @function
tess_plugin_array_view:
	testq %rdi, %rdi
	je .Lplugin_array_view_empty
	movq 8(%rdi), %rax
	movq (%rdi), %rdx
	ret
.Lplugin_array_view_empty:
	xorl %eax, %eax
	xorl %edx, %edx
	ret
