#!/usr/bin/env python3
"""Credential-free package build checks using a real, dependency-free Rust consumer."""
import json
import os
from pathlib import Path
import subprocess
import tempfile

BUILDER = Path(__file__).resolve().with_name("build-engine.py")
KEYS = ("SYNCJETTY_GOOGLE_CLIENT_ID", "SYNCJETTY_GOOGLE_CLIENT_SECRET")
VALUES = dict(zip(KEYS, ("fixture.apps.invalid", "literal spaces # = $(not-executed)")))

with tempfile.TemporaryDirectory(prefix="sj-build-") as temporary:
    root = Path(temporary)
    (root / "src").mkdir()
    (root / "Cargo.toml").write_text('[package]\nname="syncjetty"\nversion="0.0.0"\nedition="2024"\n')
    # Assert compiled values, rather than assuming environment forwarding enables OAuth.
    (root / "src/main.rs").write_text('''fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    assert_eq!(option_env!("SYNCJETTY_GOOGLE_CLIENT_ID"), Some(args[0].as_str()));
    assert_eq!(option_env!("SYNCJETTY_GOOGLE_CLIENT_SECRET"), Some(args[1].as_str()));
}
''')
    (root / "Cargo.lock").write_text('version = 4\n[[package]]\nname = "syncjetty"\nversion = "0.0.0"\n')
    env = {key: value for key, value in os.environ.items() if key not in KEYS}
    env.update(XDG_CONFIG_HOME=str(root / "config"), HOME=str(root / "home"),
               CARGO_HOME=os.environ.get("CARGO_HOME", str(Path.home() / ".cargo")),
               RUSTUP_HOME=os.environ.get("RUSTUP_HOME", str(Path.home() / ".rustup")),
               CARGO_TARGET_DIR=str(root / "target"), CARGO_NET_OFFLINE="true")
    publisher = root / "config/syncjetty/publisher.json"
    publisher.parent.mkdir(parents=True)
    binary = root / "target/release/syncjetty"

    def write_config(content, mode=0o600):
        publisher.write_text(content)
        publisher.chmod(mode)

    def build(success, environment=None, expected=VALUES):
        if binary.exists():
            binary.unlink()
        result = subprocess.run(["python3", str(BUILDER)], cwd=root, env=environment or env,
                                capture_output=True, text=True, timeout=15)
        assert (result.returncode == 0) == success, result.stdout + result.stderr
        for value in (*VALUES.values(), *expected.values()):
            assert value not in result.stdout + result.stderr, "publisher value leaked"
        if success:
            subprocess.run([str(binary), *(expected[key] for key in KEYS)], check=True, timeout=2)
        else:
            assert not binary.exists(), "invalid provisioning compiled an engine"
            assert "publisher provisioning" in result.stderr

    build(False)  # No environment or file must never silently disable Google.
    write_config(json.dumps(VALUES))
    build(True)
    override = dict(zip(KEYS, ("override.apps.invalid", "override literal secret")))
    build(True, dict(env, **override), override)
    for invalid_env in ({KEYS[0]: VALUES[KEYS[0]]}, {KEYS[0]: "", KEYS[1]: "secret"}):
        build(False, dict(env, **invalid_env))  # No accidental mixture of publishers.
    for content in ("invalid JSON", "[]", "null", json.dumps({KEYS[0]: "id"}),
                    json.dumps(dict(VALUES, token="must-not-be-embedded")),
                    json.dumps(dict(VALUES, **{KEYS[1]: "\n"})),
                    json.dumps(dict(VALUES, **{KEYS[0]: 123}))):
        write_config(content)
        build(False)
    write_config(json.dumps(VALUES), 0o644)
    build(False)
    publisher.chmod(0o600)
    saved = publisher.with_suffix(".saved")
    publisher.rename(saved)
    publisher.symlink_to(saved)
    build(False)
    publisher.unlink()
    saved.rename(publisher)
    parent = publisher.parent
    parent.rename(parent.with_name("retained"))
    parent.symlink_to(parent.with_name("retained"), target_is_directory=True)
    build(False)
    build(True, dict(env, **override), override)  # Explicit variables do not read the file.
    parent.unlink()
    parent.mkdir()
    publisher.mkdir()
    build(False)
    os.mkfifo(publisher.with_name("fifo"), 0o600)
    publisher.rmdir()
    publisher.with_name("fifo").rename(publisher)
    build(False)  # Nonregular input must fail promptly, not block on a FIFO.
    default_publisher = root / "home/.config/syncjetty/publisher.json"
    default_publisher.parent.mkdir(parents=True)
    default_publisher.write_text(json.dumps(VALUES))
    default_publisher.chmod(0o600)
    build(True, dict(env, XDG_CONFIG_HOME=""))
    without_xdg = dict(env)
    without_xdg.pop("XDG_CONFIG_HOME")
    build(True, without_xdg)

print("PASS: compiled OAuth values, override precedence, and missing/unsafe provisioning rejection")
