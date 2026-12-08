"""Exercise the real GIO installer without touching the running desktop.

Usage: python3 tests/support/gio_install.py target/gio/libsyncjetty-gio.so
Build the real module first. No root privileges or personal XDG paths are used.
"""
import os
import pathlib
import subprocess
import sys
import tempfile


MODULE = pathlib.Path(sys.argv[1]).resolve()
assert MODULE.is_file(), "Build the real GIO module first"
INSTALLER = pathlib.Path(__file__).resolve().parents[2] / "packaging/gio/install.sh"
EXPECTED = MODULE.read_bytes()


def run(action, destination, env, source=MODULE, success=True):
    result = subprocess.run(["sh", str(INSTALLER), action, str(destination), str(source)],
                            env=env, capture_output=True, text=True, timeout=5)
    assert (result.returncode == 0) == success, result.stdout + result.stderr
    return result


with tempfile.TemporaryDirectory(prefix="syncjetty-gio-install-") as temporary:
    root = pathlib.Path(temporary)
    home = root / "home"
    home.mkdir()
    env = dict(os.environ, HOME=str(home), XDG_CONFIG_HOME=str(home / "config"),
               XDG_DATA_HOME=str(home / "data"), XDG_STATE_HOME=str(home / "state"))
    env.pop("DESTDIR", None)
    protected = {
        home / "config/gtk-3.0/bookmarks": b"file:///unrelated/bookmark User bookmark\n",
        home / "config/mimeapps.list": b"[Default Applications]\ninode/directory=unrelated.desktop;\n",
        home / "config/user-preferences": b"unchanged user preferences\0\xff",
        home / "approved-drive/local-file": b"retained account bytes\0\xfe",
        home / "state/syncjetty/account-state": b"existing activation approval\0\xfd",
    }
    for path, contents in protected.items():
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(contents)
        path.chmod(0o600)

    for mode in ("system-staged", "user", "absolute"):
        current_env = env.copy()
        if mode == "system-staged":
            current_env["DESTDIR"] = str(root / "package")
            directory = pathlib.Path(subprocess.check_output(
                ["pkg-config", "--variable=giomoduledir", "gio-2.0"], text=True).strip())
            assert directory.is_absolute()
            destination = directory
            installed = root / "package" / directory.relative_to("/")
        elif mode == "user":
            destination = "--user"
            installed = home / ".local/lib/gio/modules"
        else:
            destination = installed = root / "explicit-modules"
        installed.mkdir(parents=True)
        unrelated = installed / "unrelated-package-data"
        unrelated.write_bytes(b"not owned by Syncjetty\0\xff")
        unrelated_module = installed / "libunrelated-fixture.so"
        unrelated_module.write_bytes(EXPECTED)
        owned = installed / "libsyncjetty-gio.so"
        for update in (False, True):
            if update:
                owned.write_bytes(b"outdated owned module")
            result = run("install", destination, current_env)
            assert owned.read_bytes() == EXPECTED
            assert owned.stat().st_mode & 0o777 == 0o755
            cache = (installed / "giomodule.cache").read_text()
            assert any(line.startswith("libsyncjetty-gio.so:") for line in cache.splitlines()), cache
            assert unrelated.read_bytes() == b"not owned by Syncjetty\0\xff"
            assert unrelated_module.read_bytes() == EXPECTED
            assert any(line.startswith("libunrelated-fixture.so:") for line in cache.splitlines()), cache
            if mode == "system-staged":
                assert "Staged only" in result.stdout
            if mode == "user":
                assert "does not automatically discover" in result.stdout
        run("install", destination, current_env, root / "missing-module.so", success=False)
        assert owned.read_bytes() == EXPECTED, "Failed update must preserve the installed module"
        for _ in range(2):
            run("uninstall", destination, current_env)
            assert not owned.exists()
            cache_path = installed / "giomodule.cache"
            assert not cache_path.exists() or "libsyncjetty-gio.so:" not in cache_path.read_text()
            assert unrelated.read_bytes() == b"not owned by Syncjetty\0\xff"
            assert unrelated_module.read_bytes() == EXPECTED
            assert "libunrelated-fixture.so:" in cache_path.read_text()
        for path, contents in protected.items():
            assert path.read_bytes() == contents
            assert path.stat().st_mode & 0o777 == 0o600
        print(f"PASS {mode}: real install/update/removal, discovery cache, failed update retention; unrelated files, account locations, approvals, bookmarks, associations and preferences preserved")

    run("install", "relative-modules", env, success=False)
    run("install", root / "invalid-stage", dict(env, DESTDIR="relative-stage"), success=False)
    assert not (root / "invalid-stage").exists()
    print("PASS invalid relative install/staging destinations rejected without installation")
