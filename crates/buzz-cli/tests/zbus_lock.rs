//! Guards RUSTSEC-2026-0752 (GHSA-jpqc-cvpm-8cx4): zbus releases before
//! 5.19.3 on the 5.x line and before 6.12.0 on the 6.x line can deadlock a
//! D-Bus service that registers or unregisters objects while answering calls.
//! The workspace lockfile carries both the Linux keyring path in buzz-cli
//! (zbus 6) and the mesh-llm keyring path (zbus 5), so both must stay on
//! fixed releases.

use std::fs;
use std::path::PathBuf;

fn lock_packages() -> Vec<(String, String)> {
    let lock_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.lock");
    let lock = fs::read_to_string(&lock_path)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", lock_path.display()));
    let mut packages = Vec::new();
    let mut name = None;
    let mut version = None;
    for line in lock.lines().chain(std::iter::once("[[package]]")) {
        let line = line.trim();
        if line == "[[package]]" {
            if let (Some(n), Some(v)) = (name.take(), version.take()) {
                packages.push((n, v));
            }
        } else if let Some(value) = line.strip_prefix("name = \"") {
            name = value.strip_suffix('"').map(str::to_owned);
        } else if let Some(value) = line.strip_prefix("version = \"") {
            version = value.strip_suffix('"').map(str::to_owned);
        }
    }
    packages
}

fn version_triple(version: &str) -> (u64, u64, u64) {
    let mut parts = version.split('.');
    let major = parts.next().and_then(|v| v.parse().ok()).unwrap();
    let minor = parts.next().and_then(|v| v.parse().ok()).unwrap();
    let patch = parts.next().and_then(|v| v.parse().ok()).unwrap();
    (major, minor, patch)
}

#[test]
fn lockfile_pins_zbus_to_rustsec_2026_0752_fixed_releases() {
    let zbus_versions: Vec<String> = lock_packages()
        .into_iter()
        .filter(|(name, _)| name == "zbus")
        .map(|(_, version)| version)
        .collect();

    assert!(
        !zbus_versions.is_empty(),
        "Cargo.lock contains no zbus entry"
    );
    for version in &zbus_versions {
        let parsed = version_triple(version);
        let fixed = match parsed.0 {
            5 => (5, 19, 3),
            6 => (6, 12, 0),
            _ => continue,
        };
        assert!(
            parsed >= fixed,
            "vulnerable zbus {version} still present in Cargo.lock"
        );
    }
}
