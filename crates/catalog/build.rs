//! Compiles the shared C++20 template fixture when `arm-none-eabi-g++` is available
//! to verify zero-Lua pure-Rust visualizer parity against real compiler DWARF output.

use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo::rustc-check-cfg=cfg(has_arm_gcc)");
    println!("cargo::rerun-if-changed=build.rs");
    let fixture = PathBuf::from("../visualizer/tests/fixtures/templates.cpp");
    println!("cargo::rerun-if-changed={}", fixture.display());
    if !fixture.is_file() {
        return;
    }
    let output = PathBuf::from(std::env::var_os("OUT_DIR").expect("set by cargo")).join("t.elf");
    let compiled = Command::new("arm-none-eabi-g++")
        .args([
            "-mcpu=cortex-m7",
            "-mthumb",
            "-mfpu=fpv5-d16",
            "-mfloat-abi=hard",
            "-std=c++20",
            "-O0",
            "-g",
            "-gdwarf-5",
            "-fno-rtti",
            "-fno-exceptions",
            "-nostdlib",
            "-Wl,-e,entry",
            "-Wl,-Ttext=0x08000000",
            "-Wl,-Tdata=0x20000000",
        ])
        .arg(&fixture)
        .arg("-o")
        .arg(&output)
        .status()
        .map(|status| status.success())
        .unwrap_or(false);
    if compiled {
        println!("cargo::rustc-cfg=has_arm_gcc");
        println!("cargo::rustc-env=FIXTURE_ELF={}", output.display());
    }
}
