fn main() {
    println!("cargo:rerun-if-changed=assets/rbeaver.ico");
    println!("cargo:rerun-if-changed=assets/rbeaver.svg");
    println!("cargo:rerun-if-env-changed=RBEAVER_BUILD_DATE");
    println!("cargo:rustc-env=RBEAVER_BUILD_DATE={}", compute_build_date());
    #[cfg(target_os = "windows")]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/rbeaver.ico");
        res.set("ProductName", "RBeaver");
        res.set("FileDescription", "RBeaver — Native Database IDE");
        res.set("OriginalFilename", "rbeaver.exe");
        res.set("LegalCopyright", "MIT OR Apache-2.0");
        if let Err(err) = res.compile() {
            panic!("failed to compile Windows resources: {err}");
        }
    }
}

fn compute_build_date() -> String {
    if let Ok(override_date) = std::env::var("RBEAVER_BUILD_DATE") {
        let trimmed = override_date.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    // Howard Hinnant's civil_from_days algorithm (days since 1970-01-01).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}
