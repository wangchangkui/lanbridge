use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn find_netfx_dir() -> Option<PathBuf> {
    let windir = env::var("SystemRoot")
        .or_else(|_| env::var("windir"))
        .unwrap_or_else(|_| r"C:\Windows".to_string());
    for arch_dir in ["Framework64", "Framework"] {
        let dir = Path::new(&windir)
            .join("Microsoft.NET")
            .join(arch_dir)
            .join("v4.0.30319");
        if dir.join("csc.exe").is_file() {
            return Some(dir);
        }
    }
    None
}

fn compile_helper(csc: &Path, args: &[String], label: &str) {
    let status = Command::new(csc)
        .args(args)
        .status()
        .unwrap_or_else(|e| panic!("failed to invoke csc.exe for {label}: {e}"));
    if !status.success() {
        panic!("csc.exe failed while compiling {label} (exit {status})");
    }
}

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let src_dir = manifest_dir.join("native-win");
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let helpers_out = out_dir.join("helpers");
    std::fs::create_dir_all(&helpers_out).unwrap();

    for name in [
        "perception-helper-win.cs",
        "input-helper-win.cs",
        "overlay-helper-win.cs",
    ] {
        println!("cargo:rerun-if-changed=native-win/{name}");
    }
    println!("cargo:rerun-if-changed=build.rs");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return;
    }

    let framework = find_netfx_dir().expect(
        "could not find .NET Framework v4.0.30319 csc.exe required to build Windows native computer-use helpers",
    );
    let csc = framework.join("csc.exe");
    let windir = env::var("SystemRoot")
        .or_else(|_| env::var("windir"))
        .unwrap_or_else(|_| r"C:\Windows".to_string());
    let winmd = Path::new(&windir).join("System32").join("WinMetadata");

    // 1. perception-helper.exe (UI Automation + Windows.Media.Ocr + Magnification capture)
    let mut perc_refs = vec![
        framework.join("WPF").join("UIAutomationClient.dll"),
        framework.join("WPF").join("UIAutomationTypes.dll"),
        framework.join("WPF").join("WindowsBase.dll"),
        PathBuf::from("System.Drawing.dll"),
        PathBuf::from("System.Web.Extensions.dll"),
        framework.join("System.Runtime.WindowsRuntime.dll"),
        framework.join("System.Runtime.dll"),
        framework.join("System.Threading.Tasks.dll"),
    ];
    for md in [
        "Foundation",
        "Media",
        "Graphics",
        "Globalization",
        "Storage",
        "Security",
    ] {
        perc_refs.push(winmd.join(format!("Windows.{md}.winmd")));
    }
    let mut perc_args = vec![
        "/nologo".to_string(),
        "/optimize+".to_string(),
        "/platform:anycpu".to_string(),
        format!("/out:{}", helpers_out.join("perception-helper.exe").display()),
    ];
    for r in perc_refs {
        perc_args.push(format!("/r:{}", r.display()));
    }
    perc_args.push(src_dir.join("perception-helper-win.cs").display().to_string());
    compile_helper(&csc, &perc_args, "perception-helper.exe");

    // 2. input-helper.exe (scan-code keys, Unicode typing, eased relative mouse deltas)
    let input_args = vec![
        "/nologo".to_string(),
        "/optimize+".to_string(),
        "/platform:anycpu".to_string(),
        format!("/out:{}", helpers_out.join("input-helper.exe").display()),
        "/r:System.Web.Extensions.dll".to_string(),
        src_dir.join("input-helper-win.cs").display().to_string(),
    ];
    compile_helper(&csc, &input_args, "input-helper.exe");

    // 3. overlay-helper.exe (click-through transparent cursor, ripples, HUD, captions)
    let overlay_args = vec![
        "/nologo".to_string(),
        "/optimize+".to_string(),
        "/platform:anycpu".to_string(),
        "/target:winexe".to_string(),
        format!("/out:{}", helpers_out.join("overlay-helper.exe").display()),
        "/r:System.Windows.Forms.dll".to_string(),
        "/r:System.Drawing.dll".to_string(),
        "/r:System.Web.Extensions.dll".to_string(),
        src_dir.join("overlay-helper-win.cs").display().to_string(),
    ];
    compile_helper(&csc, &overlay_args, "overlay-helper.exe");
}
