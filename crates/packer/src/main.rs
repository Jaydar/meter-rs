use std::{fs, io::Write, path::Path, process::Command, time::Instant};
use anyhow::{Result, ensure};
use sha2::{Digest, Sha256};
use windows_sys::Win32::System::{ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS}, Threading::GetCurrentProcess};

use monix_core::delta;

fn compress(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut packed = Vec::new();
    let quality = if cfg!(debug_assertions) { 3 } else { 9 };
    brotli::CompressorWriter::new(&mut packed, 65536, quality, 22).write_all(bytes)?;
    Ok(packed)
}

fn package(mut base: Vec<u8>, targets: [&[u8]; 2], report: &mut String) -> Result<Vec<u8>> {
    use std::fmt::Write;
    let len = base.len();
    let mut footer = len.to_le_bytes().to_vec();
    footer.extend(Sha256::digest(&base));
    for (name, bytes) in ["app", "service"].into_iter().zip(targets) {
        eprintln!("Computing {name} delta...");
        let started = Instant::now();
        let mut patch = Vec::new();
        bsdiff::diff(&base[..len], bytes, &mut patch)?;
        let packed = compress(&patch)?;
        writeln!(report, "{name}: original={}, delta={}, compressed_delta={}, elapsed={:?}",
            bytes.len(), patch.len(), packed.len(), started.elapsed())?;
        for n in [packed.len(), patch.len(), bytes.len()] {
            footer.extend(n.to_le_bytes());
        }
        footer.extend(Sha256::digest(bytes));
        base.extend(packed);
    }
    base.extend(footer);
    base.extend(Sha256::digest(&base));
    base.extend(delta::MAGIC);
    Ok(base)
}

fn build(dir: &Path, package: &str, feature: &str) -> Result<Vec<u8>> {
    let started = Instant::now();
    let mut cmd = Command::new(env!("CARGO"));
    cmd.args(["build", "--locked", "-p", package]);
    if !cfg!(debug_assertions) { cmd.arg("--release"); }
    if feature == "installed" { cmd.arg("--no-default-features"); }
    if !feature.is_empty() { cmd.args(["--features", feature]); }
    ensure!(cmd.status()?.success(), "Failed to build {package} {feature}");
    eprintln!("{package} {feature}: {:.2?}", started.elapsed());
    Ok(fs::read(dir.join(if package == "monix" { "monix-rs.exe" } else { "monix-service.exe" }))?)
}

fn main() -> Result<()> {
    use std::fmt::Write;
    std::env::set_current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))?;
    let dir = std::env::current_exe()?.parent().unwrap().to_owned();
    let out = if cfg!(debug_assertions) { dir.join("delta-probe") } else { dir.with_file_name("dist") };
    fs::create_dir_all(&out)?;
    let started = Instant::now();
    eprintln!("[1/5] Building standalone service");
    let service = build(&dir, "monix-service", "")?;
    eprintln!("[2/5] Building standalone app");
    let app = build(&dir, "monix", "installed")?;
    eprintln!("[3/5] Building portable app with delta decoder");
    let base = build(&dir, "monix", "delta")?;
    if cfg!(debug_assertions) {
        eprintln!("Restoring default debug binary");
        drop(build(&dir, "monix", "")?);
    }
    let output = out.join("monix-rs.exe");
    if let Ok(previous) = fs::read(&output)
        && previous.starts_with(&base)
        && let Ok([a, s]) = delta::restore(&previous)
        && a == app && s == service
    {
        println!("已校验，跳过重复打包 ({:.2?})：{}", started.elapsed(), output.display());
        return Ok(());
    }
    let mut report = format!("Monix {} / {} / bytes\n", env!("CARGO_PKG_VERSION"), dir.display());
    writeln!(report, "portable={}", base.len())?;
    eprintln!("[4/5] Computing binary deltas");
    let package = package(base, [&app, &service], &mut report)?;
    eprintln!("[5/5] Restoring and verifying both binaries");
    let start = Instant::now();
    let [a, s] = delta::restore(&package)?;
    ensure!(a == app && s == service, "Round-trip mismatch");
    writeln!(report, "restore={:?}, verified=byte-for-byte", start.elapsed())?;
    let mut memory = PROCESS_MEMORY_COUNTERS::default();
    let size = size_of_val(&memory) as u32;
    ensure!(unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut memory, size) } != 0);
    writeln!(report, "packer_peak_working_set={}", memory.PeakWorkingSetSize)?;
    writeln!(report, "delta_total={}, elapsed={:.2?}", package.len(), started.elapsed())?;
    println!("{report}");
    fs::write(dir.join("pack-report.txt"), report)?;
    fs::write(&output, package)?;
    println!("输出：{}", output.display());
    Ok(())
}

#[test]
fn round_trip_and_corruption() -> Result<()> {
    let source = b"Monix portable app and service".repeat(20);
    let targets: [&[u8]; 2] = [b"Monix app", b"Monix service"];
    let mut data = package(source, targets, &mut String::new())?;
    assert_eq!(delta::restore(&data)?, targets);
    for n in 0..data.len() {
        assert!(delta::restore(&data[..n]).is_err());
    }
    for i in [0, 600, data.len() - 12] {
        data[i] ^= 1;
        assert!(delta::restore(&data).is_err());
        data[i] ^= 1;
    }
    Ok(())
}
