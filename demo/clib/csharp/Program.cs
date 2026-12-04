using System;
using System.IO;
using System.Runtime.InteropServices;

internal static class Program
{
    // Tess cdylib ABI: return TessStatus and write the result through out_ret.
    // `Int` maps to int64_t (long).
    [DllImport("tess_clib", CallingConvention = CallingConvention.Cdecl)]
    private static extern int tess_clib_add(long a, long b, out long result);

    private static int Main(string[] args)
    {
        string? rawPath = args.Length > 0
            ? args[0]
            : Environment.GetEnvironmentVariable("TESS_CLIB_LIB");
        string path = Path.GetFullPath(rawPath ?? DefaultLibraryPath());

        if (!File.Exists(path))
        {
            Console.Error.WriteLine($"error: library not found: {path}");
            Console.Error.WriteLine("build it first: demo/clib/build.ps1 (Windows) or demo/clib/build.sh (Unix)");
            return 1;
        }

        // Resolve "tess_clib" to the explicit path so the demo does not depend on
        // the platform DLL search order. Register before the first P/Invoke.
        NativeLibrary.SetDllImportResolver(
            typeof(Program).Assembly,
            (name, assembly, searchPath) =>
                name == "tess_clib" ? NativeLibrary.Load(path) : IntPtr.Zero);

        (long A, long B, long Expected)[] cases =
        {
            (2, 3, 5),
            (-4, 4, 0),
            (0, 0, 0),
        };

        int failures = 0;
        foreach ((long a, long b, long expected) in cases)
        {
            int status = tess_clib_add(a, b, out long got);
            bool ok = status == 0 && got == expected;
            Console.WriteLine($"tess_clib_add({a}, {b}) = {got}  {(ok ? "OK" : "FAIL")}");
            if (!ok)
            {
                failures++;
            }
        }

        // Tess checks integer overflow; long.MaxValue + 1 panics and maps to status 1.
        int overflowStatus = tess_clib_add(long.MaxValue, 1, out _);
        bool overflowOk = overflowStatus == 1;
        Console.WriteLine(
            $"tess_clib_add({long.MaxValue}, 1) -> status {overflowStatus} (panic: overflow)  " +
            (overflowOk ? "OK" : "FAIL"));
        if (!overflowOk)
        {
            failures++;
        }

        return failures == 0 ? 0 : 1;
    }

    private static string DefaultLibraryPath()
    {
        // bin/<Configuration>/<TargetFramework>/ -> project root is three levels up.
        string projectDir = Path.GetFullPath(Path.Combine(AppContext.BaseDirectory, "..", "..", ".."));
        string name = OperatingSystem.IsWindows()
            ? "tess_clib.dll"
            : OperatingSystem.IsMacOS()
                ? "tess_clib.dylib"
                : "tess_clib.so";
        return Path.Combine(projectDir, "..", "build", "tess_clib", name);
    }
}
