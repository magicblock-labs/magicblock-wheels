use std::{path::Path, process::Command};

#[test]
fn resize_rent_in_litesvm() {
    let fixture = env!("CARGO_MANIFEST_DIR");
    // Give the nested SBF build its own Cargo target directory.
    let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("resize-rent-sbf");
    let deploy = target.join("deploy");
    let build = Command::new("cargo-build-sbf")
        .current_dir(fixture)
        .arg("--sbf-out-dir")
        .arg(&deploy)
        .args(["--", "--locked", "--target-dir"])
        .arg(&target)
        .status()
        .expect("failed to launch cargo-build-sbf (see rust/README.md)");
    assert!(build.success(), "SBF build failed with {build}");

    let tests = Command::new("uv")
        .current_dir(fixture)
        .env("SBF_OUT_PATH", deploy)
        .args(["run", "--script", "test_resize_rent.py"])
        .status()
        .expect("failed to launch uv (see rust/README.md)");
    assert!(tests.success(), "LiteSVM tests failed with {tests}");
}
