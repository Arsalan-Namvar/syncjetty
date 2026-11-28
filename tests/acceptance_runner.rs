use std::process::Command;

#[test]
fn acceptance_steps_stop_on_failure() {
    let output = Command::new("python3")
        .args(["-m", "unittest", "discover", "-s", "tests/acceptance", "-v"])
        .env("SYNCJETTY_ACCEPTANCE_BINARY", env!("CARGO_BIN_EXE_syncjetty"))
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .output().unwrap();
    println!("{}", String::from_utf8_lossy(&output.stdout));
    eprintln!("{}", String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "acceptance runner regressions failed");
}
