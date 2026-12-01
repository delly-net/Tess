//! Smoke test: verify inkwell can build and verify a trivial LLVM module.

#[cfg(windows)]
#[link(name = "LLVM-C")]
extern "C" {}

use inkwell::context::Context;
use inkwell::targets::{InitializationConfig, Target};

fn main() {
    // Force the `tessc` crate (which defines the LLVM target-init wrappers)
    // to participate in the link.
    let _ = tessc::check_source;
    Target::initialize_x86(&InitializationConfig::default());

    let context = Context::create();
    let module = context.create_module("smoke");
    let i64_type = context.i64_type();
    let fn_type = i64_type.fn_type(&[], false);
    let function = module.add_function("answer", fn_type, None);
    let entry = context.append_basic_block(function, "entry");
    let builder = context.create_builder();
    builder.position_at_end(entry);
    let forty_two = i64_type.const_int(42, false);
    builder.build_return(Some(&forty_two)).expect("return");
    module.verify().expect("module should verify");
    print!("{}", module.print_to_string().to_string());
}
