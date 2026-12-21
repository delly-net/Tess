//! v0.5 M24 seventh slice: performance benchmarks and the M24 gate.
//!
//! `bench_programs_build_and_run` runs with the default `cargo test` and
//! smoke-tests the five fixtures under `tests/fixtures/bench/`: each program is
//! built with the Rust reference compiler and must print its fixed checksum.
//!
//! `performance_gate` is `#[ignore]`d and must run against a release `tessrc`:
//!
//! ```text
//! cargo test --release --test bench -- --ignored --nocapture
//! ```
//!
//! Gates (plan §12.5 and §16):
//!
//! * every runtime benchmark is at most 2x its recorded baseline;
//! * a generated medium project (16 modules, 6400+ lines) compiles in at most
//!   1500 ms;
//! * startup is at most 5 ms on Linux. Windows wall time necessarily includes
//!   process creation and PE loading, whose floor already exceeds 5 ms for an
//!   empty program, so the absolute gate is printed but not enforced there; the
//!   2x baseline gate still applies.
//!
//! The plan called for a clang `-O2` baseline, but LLVM/clang were removed in
//! M24 and §12.6 forbids probing them in the default build. The baseline is
//! therefore a recorded v0.5 self-baseline: it lives under `compiler/target/`
//! (never committed), is created on the first run and re-recorded with
//! `TESS_BENCH_UPDATE=1` (or `TESS_BENCH_BASELINE=<path>` to use another file).
//! Absolute machine timings are never written into committed documents.

#![cfg(all(
    target_arch = "x86_64",
    any(target_os = "linux", target_os = "windows")
))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Runtime benchmarks: fixture stem and the checksum they must print.
const BENCHES: &[(&str, &str)] = &[
    ("arrays", "995990000"),
    ("generics", "1004999995"),
    ("strings", "20204"),
    ("structs_enums", "423205642"),
];

/// Startup benchmark: empty `main`, expected empty stdout.
const STARTUP: &str = "startup";

const STARTUP_ABSOLUTE_GATE_MS: f64 = 5.0;
const COMPILE_GATE_MS: f64 = 1500.0;
const RELATIVE_GATE: f64 = 2.0;
const RUNTIME_RUNS: usize = 7;
const STARTUP_RUNS: usize = 20;
const COMPILE_RUNS: usize = 3;

fn serial() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn fixture_dir() -> PathBuf {
    manifest_dir().join("tests").join("fixtures").join("bench")
}

fn target_dir() -> PathBuf {
    manifest_dir().join("target")
}

fn tessrc() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_tessrc"))
}

fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = target_dir().join(format!("bench-{label}-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&dir).expect("create bench work dir");
    dir
}

fn exe_path(dir: &Path, stem: &str) -> PathBuf {
    if cfg!(target_os = "windows") {
        dir.join(format!("{stem}.exe"))
    } else {
        dir.join(stem)
    }
}

fn render(output: &Output) -> String {
    format!(
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn build_program(src: &Path, out: &Path) {
    let output = Command::new(tessrc())
        .arg("build")
        .arg("-o")
        .arg(out)
        .arg(src)
        .output()
        .expect("spawn tessrc build");
    assert!(
        output.status.success(),
        "tessrc build failed for {}:\n{}",
        src.display(),
        render(&output)
    );
}

fn run_stdout(exe: &Path) -> String {
    let output = Command::new(exe).output().expect("run benchmark program");
    assert!(
        output.status.success(),
        "benchmark {} exited with {}:\n{}",
        exe.display(),
        output.status,
        render(&output)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn median_ms(mut samples: Vec<Duration>) -> f64 {
    assert!(!samples.is_empty(), "no samples");
    samples.sort();
    let n = samples.len();
    let nanos = if n % 2 == 1 {
        samples[n / 2].as_secs_f64() * 1000.0
    } else {
        (samples[n / 2 - 1].as_secs_f64() + samples[n / 2].as_secs_f64()) * 500.0
    };
    nanos
}

/// Warm up, then measure `runs` wall-clock samples of the process.
fn measure_exe(exe: &Path, warmups: usize, runs: usize) -> f64 {
    for _ in 0..warmups {
        let status = Command::new(exe)
            .stdout(Stdio::null())
            .status()
            .expect("run benchmark warmup");
        assert!(status.success(), "warmup failed for {}", exe.display());
    }
    let mut samples = Vec::with_capacity(runs);
    for _ in 0..runs {
        let start = Instant::now();
        let status = Command::new(exe)
            .stdout(Stdio::null())
            .status()
            .expect("run benchmark sample");
        let elapsed = start.elapsed();
        assert!(status.success(), "sample failed for {}", exe.display());
        samples.push(elapsed);
    }
    median_ms(samples)
}

/// Deterministic medium project used for the compile-time gate.
///
/// 16 modules x 41 functions (40 helpers plus `sum`) is 6400+ lines. Every
/// module is generated from the same template so repeated runs compile the
/// same bytes.
fn write_medium_project(dir: &Path) -> PathBuf {
    const MODULES: usize = 16;
    const FUNCS: usize = 40;

    for m in 0..MODULES {
        let mut text = String::new();
        text.push_str("fn f0(x: Int) -> Int {\n    return x * 3 + 1;\n}\n\n");
        for i in 1..FUNCS {
            text.push_str(&format!(
                "fn f{i}(x: Int) -> Int {{\n    var acc = x;\n    var j = 0;\n    while (j < 4) {{\n        acc = acc + {i} * j;\n        j = j + 1;\n    }}\n    return acc;\n}}\n\n"
            ));
        }
        text.push_str("pub fn sum(x: Int) -> Int {\n    var a = x;\n");
        for i in 0..FUNCS {
            text.push_str(&format!("    a = a + f{i}(a % 7);\n"));
        }
        text.push_str("    return a;\n}\n");
        fs::write(dir.join(format!("m{m}.tess")), text).expect("write medium module");
    }

    let mut main = String::new();
    for m in 0..MODULES {
        main.push_str(&format!("import \"m{m}.tess\" as m{m};\n"));
    }
    main.push_str("\nfn main() -> Unit {\n    var acc = 0;\n");
    for m in 0..MODULES {
        main.push_str(&format!("    acc = acc + m{m}::sum({m});\n"));
    }
    main.push_str("    print(format(\"{}\", acc));\n    return;\n}\n");
    let path = dir.join("main.tess");
    fs::write(&path, main).expect("write medium main");
    path
}

fn measure_compile(work: &Path) -> f64 {
    let project = work.join("medium");
    fs::create_dir_all(&project).expect("create medium project dir");
    let main = write_medium_project(&project);

    // Warm caches and verify the project builds before timing it.
    let warm = project.join("warm.exe");
    build_program(&main, &warm);

    let mut samples = Vec::with_capacity(COMPILE_RUNS);
    for i in 0..COMPILE_RUNS {
        let out = project.join(format!("timed-{i}.exe"));
        let start = Instant::now();
        let status = Command::new(tessrc())
            .arg("build")
            .arg("-o")
            .arg(&out)
            .arg(&main)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("spawn tessrc for compile benchmark");
        let elapsed = start.elapsed();
        assert!(status.success(), "medium project build failed");
        samples.push(elapsed);
    }

    let produced = run_stdout(&project.join("timed-0.exe"));
    assert!(
        !produced.is_empty() && produced.chars().all(|c| c == '-' || c.is_ascii_digit()),
        "medium project printed an unexpected result: {produced:?}"
    );
    median_ms(samples)
}

fn host_label() -> String {
    format!("{} {}", std::env::consts::OS, std::env::consts::ARCH)
}

fn baseline_path() -> PathBuf {
    match std::env::var_os("TESS_BENCH_BASELINE") {
        Some(path) => PathBuf::from(path),
        None => target_dir().join("bench-baseline.txt"),
    }
}

fn read_baseline(path: &Path) -> Vec<(String, f64)> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(_) => return Vec::new(),
    };
    let mut entries = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = match line.split_once('=') {
            Some(pair) => pair,
            None => continue,
        };
        if let Ok(ms) = value.trim().parse::<f64>() {
            entries.push((key.trim().to_string(), ms));
        }
    }
    entries
}

fn write_baseline(path: &Path, results: &[(String, f64)]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create baseline parent");
    }
    let recorded = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    let mut text = String::new();
    text.push_str("# tess bench baseline (generated by tests/bench.rs; not committed)\n");
    text.push_str(&format!("# version={}\n", env!("CARGO_PKG_VERSION")));
    text.push_str(&format!("# host={}\n", host_label()));
    text.push_str(&format!("# recorded_unix={recorded}\n"));
    text.push_str(&format!(
        "# runs: runtime={RUNTIME_RUNS} startup={STARTUP_RUNS} compile={COMPILE_RUNS}\n"
    ));
    text.push_str("# Re-record with TESS_BENCH_UPDATE=1.\n");
    for (name, ms) in results {
        text.push_str(&format!("{name}={ms:.3}\n"));
    }
    fs::write(path, text).expect("write bench baseline");
}

fn write_report(results: &[(String, f64)], baseline: &[(String, f64)], notes: &[String]) {
    let path = target_dir().join("bench-report.txt");
    let mut text = String::new();
    text.push_str(&format!(
        "tess bench report (version {})\n",
        env!("CARGO_PKG_VERSION")
    ));
    text.push_str(&format!("host: {}\n", host_label()));
    text.push_str(&format!(
        "profile: {}\n",
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        }
    ));
    text.push_str(&format!(
        "runs: runtime={RUNTIME_RUNS} startup={STARTUP_RUNS} compile={COMPILE_RUNS}\n\n"
    ));
    text.push_str(&format!(
        "{:<18}{:>12}{:>14}{:>9}\n",
        "name", "median_ms", "baseline_ms", "ratio"
    ));
    for (name, ms) in results {
        let base = baseline
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| *value);
        match base {
            Some(base) if base > 0.0 => text.push_str(&format!(
                "{:<18}{:>12.3}{:>14.3}{:>9.2}\n",
                name,
                ms,
                base,
                ms / base
            )),
            _ => text.push_str(&format!("{:<18}{:>12.3}{:>14}{:>9}\n", name, ms, "-", "-")),
        }
    }
    for note in notes {
        text.push_str(&format!("\nnote: {note}"));
    }
    text.push('\n');
    fs::write(&path, &text).expect("write bench report");
    print!("{text}");
    println!("report written to {}", path.display());
}

#[test]
fn bench_programs_build_and_run() {
    let _guard = serial();
    let work = temp_dir("smoke");
    for (name, expected) in BENCHES {
        let src = fixture_dir().join(format!("{name}.tess"));
        let exe = exe_path(&work, name);
        build_program(&src, &exe);
        let stdout = run_stdout(&exe);
        assert_eq!(
            stdout, *expected,
            "benchmark `{name}` printed an unexpected checksum"
        );
    }
    let startup_exe = exe_path(&work, STARTUP);
    build_program(&fixture_dir().join(format!("{STARTUP}.tess")), &startup_exe);
    assert_eq!(
        run_stdout(&startup_exe),
        "",
        "startup benchmark must be silent"
    );
    let _ = fs::remove_dir_all(&work);
}

#[test]
#[ignore = "performance gate: run with `cargo test --release --test bench -- --ignored --nocapture`"]
fn performance_gate() {
    assert!(
        !cfg!(debug_assertions),
        "performance_gate requires a release build: \
         cargo test --release --test bench -- --ignored --nocapture"
    );
    let _guard = serial();
    let work = temp_dir("perf");

    let mut results: Vec<(String, f64)> = Vec::new();

    let startup_exe = exe_path(&work, STARTUP);
    build_program(&fixture_dir().join(format!("{STARTUP}.tess")), &startup_exe);
    results.push((
        "startup_ms".to_string(),
        measure_exe(&startup_exe, 3, STARTUP_RUNS),
    ));

    for (name, expected) in BENCHES {
        let src = fixture_dir().join(format!("{name}.tess"));
        let exe = exe_path(&work, name);
        build_program(&src, &exe);
        assert_eq!(
            run_stdout(&exe),
            *expected,
            "benchmark `{name}` printed an unexpected checksum"
        );
        results.push((format!("{name}_ms"), measure_exe(&exe, 2, RUNTIME_RUNS)));
    }

    results.push(("compile_ms".to_string(), measure_compile(&work)));

    let path = baseline_path();
    let update = std::env::var_os("TESS_BENCH_UPDATE").is_some();
    let mut baseline = read_baseline(&path);
    let mut notes = Vec::new();
    if baseline.is_empty() || update {
        write_baseline(&path, &results);
        notes.push(format!(
            "baseline {} at {}; relative gates apply from the next run",
            if update { "re-recorded" } else { "recorded" },
            path.display()
        ));
        baseline = results.clone();
    }

    let mut failures = Vec::new();
    for (name, ms) in &results {
        if let Some((_, base)) = baseline.iter().find(|(key, _)| key == name) {
            if *base > 0.0 {
                let ratio = ms / base;
                if ratio > RELATIVE_GATE {
                    failures.push(format!(
                        "{name}: {ms:.3} ms is {ratio:.2}x the baseline {base:.3} ms (gate {RELATIVE_GATE:.1}x)"
                    ));
                }
            }
        }
    }

    let compile_ms = results
        .iter()
        .find(|(name, _)| name == "compile_ms")
        .map(|(_, ms)| *ms)
        .unwrap_or(f64::NAN);
    if compile_ms > COMPILE_GATE_MS {
        failures.push(format!(
            "compile_ms: {compile_ms:.3} ms exceeds the {COMPILE_GATE_MS:.0} ms gate"
        ));
    }

    let startup_ms = results
        .iter()
        .find(|(name, _)| name == "startup_ms")
        .map(|(_, ms)| *ms)
        .unwrap_or(f64::NAN);
    if cfg!(target_os = "linux") {
        if startup_ms > STARTUP_ABSOLUTE_GATE_MS {
            failures.push(format!(
                "startup_ms: {startup_ms:.3} ms exceeds the {STARTUP_ABSOLUTE_GATE_MS:.1} ms gate"
            ));
        }
    } else {
        notes.push(format!(
            "startup absolute {STARTUP_ABSOLUTE_GATE_MS:.1} ms gate not enforced on {}: \
             process creation and image loading are included and measured at \
             {startup_ms:.3} ms for an empty program; only the {RELATIVE_GATE:.1}x baseline gate applies",
            std::env::consts::OS
        ));
    }

    write_report(&results, &baseline, &notes);

    assert!(
        failures.is_empty(),
        "performance gate failed:\n- {}",
        failures.join("\n- ")
    );
    let _ = fs::remove_dir_all(&work);
}
