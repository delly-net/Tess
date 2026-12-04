//! Call `tess_clib_add` from a dynamically loaded native library.
//!
//! The library is built from Tess source by compiler-tess (`build --lib`), so
//! the export uses the Tess cdylib ABI: it returns a `TessStatus` and writes
//! the result through a pointer. `Int` maps to `i64`, and overflow panics
//! (status 1) instead of wrapping.
//!
//! The demo uses only `std`: no `libloading`, no import library. On Windows it
//! calls `LoadLibraryW`/`GetProcAddress`; on Unix it calls
//! `dlopen`/`dlsym`. The library path can be passed with `--lib <path>` or
//! `TESS_CLIB_LIB`; otherwise `build/tess_clib/` is used.

use std::path::{Path, PathBuf};

type AddFn = unsafe extern "C" fn(i64, i64, *mut i64) -> i32;

#[cfg(windows)]
mod platform {
    use std::ffi::{c_void, OsStr};
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryW(name: *const u16) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
        fn FreeLibrary(module: *mut c_void) -> i32;
    }

    pub struct Library(*mut c_void);

    impl Library {
        pub fn open(path: &Path) -> Result<Self, String> {
            let wide: Vec<u16> = OsStr::new(path).encode_wide().chain(Some(0)).collect();
            let handle = unsafe { LoadLibraryW(wide.as_ptr()) };
            if handle.is_null() {
                Err(std::io::Error::last_os_error().to_string())
            } else {
                Ok(Self(handle))
            }
        }

        pub fn symbol(&self, name: &str) -> Result<*mut c_void, String> {
            let mut bytes = name.as_bytes().to_vec();
            bytes.push(0);
            let address = unsafe { GetProcAddress(self.0, bytes.as_ptr()) };
            if address.is_null() {
                Err(std::io::Error::last_os_error().to_string())
            } else {
                Ok(address)
            }
        }
    }

    impl Drop for Library {
        fn drop(&mut self) {
            unsafe {
                FreeLibrary(self.0);
            }
        }
    }
}

#[cfg(unix)]
mod platform {
    use std::ffi::{c_char, c_int, c_void, CStr, CString};
    use std::path::Path;

    const RTLD_NOW: c_int = 2;

    #[cfg_attr(target_os = "linux", link(name = "dl"))]
    unsafe extern "C" {
        fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn dlclose(handle: *mut c_void) -> c_int;
        fn dlerror() -> *mut c_char;
    }

    fn last_error() -> String {
        let message = unsafe { dlerror() };
        if message.is_null() {
            "unknown dynamic loader error".to_string()
        } else {
            unsafe { CStr::from_ptr(message) }
                .to_string_lossy()
                .into_owned()
        }
    }

    pub struct Library(*mut c_void);

    impl Library {
        pub fn open(path: &Path) -> Result<Self, String> {
            let c_path = CString::new(path.to_string_lossy().as_bytes())
                .map_err(|_| "library path contains a NUL byte".to_string())?;
            let handle = unsafe { dlopen(c_path.as_ptr(), RTLD_NOW) };
            if handle.is_null() {
                Err(last_error())
            } else {
                Ok(Self(handle))
            }
        }

        pub fn symbol(&self, name: &str) -> Result<*mut c_void, String> {
            let c_name =
                CString::new(name).map_err(|_| "symbol contains a NUL byte".to_string())?;
            let address = unsafe { dlsym(self.0, c_name.as_ptr()) };
            if address.is_null() {
                Err(last_error())
            } else {
                Ok(address)
            }
        }
    }

    impl Drop for Library {
        fn drop(&mut self) {
            unsafe {
                dlclose(self.0);
            }
        }
    }
}

fn default_library() -> PathBuf {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = manifest.parent().unwrap_or(manifest);
    let name = if cfg!(windows) {
        "tess_clib.dll"
    } else if cfg!(target_os = "macos") {
        "tess_clib.dylib"
    } else {
        "tess_clib.so"
    };
    root.join("build").join("tess_clib").join(name)
}

fn resolve_path() -> Result<PathBuf, String> {
    let mut args = std::env::args().skip(1);
    let mut path = std::env::var_os("TESS_CLIB_LIB").map(PathBuf::from);

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--lib" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--lib requires a path".to_string())?;
                path = Some(PathBuf::from(value));
            }
            "-h" | "--help" => {
                println!("usage: tess-clib-add-demo [--lib <path>]");
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }

    Ok(path.unwrap_or_else(default_library))
}

fn main() {
    let path = match resolve_path() {
        Ok(path) => path,
        Err(message) => {
            eprintln!("error: {message}");
            std::process::exit(2);
        }
    };

    if !path.is_file() {
        eprintln!("error: library not found: {}", path.display());
        eprintln!("build it first: demo/clib/build.ps1 (Windows) or demo/clib/build.sh (Unix)");
        std::process::exit(1);
    }

    let library = match platform::Library::open(&path) {
        Ok(library) => library,
        Err(message) => {
            eprintln!("error: failed to load {}: {message}", path.display());
            std::process::exit(1);
        }
    };

    let symbol = match library.symbol("tess_clib_add") {
        Ok(symbol) => symbol,
        Err(message) => {
            eprintln!("error: tess_clib_add not found: {message}");
            std::process::exit(1);
        }
    };
    let add: AddFn = unsafe { std::mem::transmute::<*mut core::ffi::c_void, AddFn>(symbol) };

    let cases = [(2_i64, 3_i64, 5_i64), (-4, 4, 0), (0, 0, 0)];

    let mut failures = 0;
    for (a, b, expected) in cases {
        let mut result: i64 = 0;
        let status = unsafe { add(a, b, &mut result as *mut i64) };
        let ok = status == 0 && result == expected;
        println!(
            "tess_clib_add({a}, {b}) = {result}  {}",
            if ok { "OK" } else { "FAIL" }
        );
        if !ok {
            failures += 1;
        }
    }

    // Tess checks integer overflow; i64::MAX + 1 panics and maps to status 1.
    let mut result: i64 = 0;
    let status = unsafe { add(i64::MAX, 1, &mut result as *mut i64) };
    let ok = status == 1;
    println!(
        "tess_clib_add({}, 1) -> status {status} (panic: overflow)  {}",
        i64::MAX,
        if ok { "OK" } else { "FAIL" }
    );
    if !ok {
        failures += 1;
    }

    std::process::exit(if failures == 0 { 0 } else { 1 });
}
