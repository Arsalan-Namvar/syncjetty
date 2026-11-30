"""Durable local publisher builds and isolated live acceptance; no automatic consent."""
import argparse
from contextlib import contextmanager
import fcntl
import json
import hashlib
import os
from pathlib import Path
import shlex
import shutil
import stat
import subprocess
import sys
import tempfile

import live_acceptance as live

KEYS = {"SYNCJETTY_GOOGLE_CLIENT_ID", "SYNCJETTY_GOOGLE_CLIENT_SECRET"}
REPO = Path(__file__).resolve().parent.parent


def outside(path):
    path = path.absolute()
    for component in (path, *path.parents):
        if component.is_symlink():
            raise ValueError("local paths must not contain symlinks")
    path = path.resolve()
    if path == REPO or REPO in path.parents:
        raise ValueError("keep local provisioning and state outside the checkout")
    return path


def directory(path):
    path = outside(path)
    path.mkdir(parents=True, mode=0o700, exist_ok=True)
    live.private(path)
    return path


def private_read(path):
    path = outside(path)
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd) as stream:
        info = os.fstat(stream.fileno())
        if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o077:
            raise ValueError("configuration must be an owner-private regular file")
        return stream.read()


def validate(values):
    if set(values) != KEYS or any(not isinstance(v, str) or not v.strip() or "\x00" in v or "\n" in v for v in values.values()):
        raise ValueError("publisher configuration requires exactly two nonempty client values")
    return values


def provision(destination, source):
    values = {}
    for line in private_read(source).splitlines():
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        if "$" in line or "`" in line:
            raise ValueError("publisher input must contain literal assignments, not shell expansions")
        parts = shlex.split(line, comments=True)
        if parts[:1] == ["export"]:
            parts = parts[1:]
        if len(parts) != 1 or "=" not in parts[0]:
            raise ValueError("publisher input must contain literal assignments only")
        key, value = parts[0].split("=", 1)
        if key in values or key not in KEYS:
            raise ValueError("publisher input contains an unknown or repeated assignment")
        values[key] = value
    validate(values)
    destination = outside(destination)
    directory(destination.parent)
    # Exclusive creation never replaces an existing publisher configuration.
    with open(destination, "x", opener=lambda p, flags: os.open(p, flags | os.O_NOFOLLOW, 0o600)) as stream:
        json.dump(values, stream)
        stream.write("\n")
        stream.flush()
        os.fsync(stream.fileno())
    print(f"Publisher configuration retained privately: {destination}")


@contextmanager
def lock(path):
    fd = os.open(path, os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
    with os.fdopen(fd, "w") as stream:
        fcntl.flock(stream, fcntl.LOCK_EX | fcntl.LOCK_NB)
        yield


def stopped(session):
    for role in session.data["processes"]:
        if session.owned(role):
            raise ValueError("stop the retained session before preparing or adopting it")
    # Refuse migration of a live FUSE mount even when process bookkeeping is stale.
    for line in Path("/proc/self/mountinfo").read_text().splitlines():
        field = line.split()[4]
        mount = Path(field.replace("\\040", " ").replace("\\011", "\t").replace("\\134", "\\"))
        if mount == session.root or session.root in mount.parents:
            raise ValueError("safely unmount the retained session before preparing or adopting it")


def desktop_socket(root):
    display = os.environ.get("WAYLAND_DISPLAY")
    runtime = os.environ.get("XDG_RUNTIME_DIR")
    if not display or not runtime or Path(display).is_absolute():
        return
    # Wayland clients resolve relative display names against the isolated runtime.
    if Path(display).name != display:
        raise ValueError("relative Wayland display must be a socket basename")
    source = Path(runtime) / display
    if not stat.S_ISSOCK(source.stat().st_mode):
        raise ValueError("desktop Wayland socket is unavailable")
    target = root / "runtime" / display
    if target.is_symlink():
        if target.resolve() == source.resolve():
            return
        target.unlink()
    elif target.exists():
        raise ValueError("isolated Wayland socket path already occupied")
    target.symlink_to(source)


def prepare(profile, publisher):
    values = validate(json.loads(private_read(publisher)))
    root = profile / "run"
    if len(os.fsencode(root / "runtime/syncjetty/control.sock")) >= 108:
        raise ValueError("choose a shorter durable profile path")
    with lock(profile / ".lock"):
        with lock(root / ".lock") if root.exists() else lock(profile / ".init-lock"):
            session = live.Session(root) if root.exists() else None
            if session:
                stopped(session)
            binary_dir = directory(profile / "bin")
            checkout = REPO.resolve()
            target = profile / "target" / hashlib.sha256(os.fsencode(checkout)).hexdigest()[:16]
            revision = subprocess.run(["git", "rev-parse", "--verify", "HEAD"], cwd=checkout,
                                      capture_output=True, text=True)
            provenance = {"checkout": str(checkout), "revision": None, "dirty": None}
            if revision.returncode == 0:
                status = subprocess.run(["git", "status", "--porcelain", "--untracked-files=normal"],
                                        cwd=checkout, capture_output=True, text=True)
                if status.returncode:
                    raise ValueError("could not determine checkout state before building")
                provenance.update(revision=revision.stdout.strip(), dirty=bool(status.stdout))
            log = profile / "build.log"
            env = os.environ.copy()
            env.update(values)
            with open(log, "w", opener=lambda p, flags: os.open(p, flags | os.O_NOFOLLOW, 0o600)) as stream, tempfile.TemporaryFile(mode="w+") as messages:
                result = subprocess.run(["cargo", "build", "--locked", "--bin", "syncjetty", "--target-dir", str(target), "--message-format=json"],
                                        cwd=checkout, env=env, stdout=messages, stderr=stream)
                messages.seek(0)
                executable = None
                for line in messages:
                    item = json.loads(line)
                    if item.get("reason") == "compiler-artifact" and item.get("target", {}).get("name") == "syncjetty" and item.get("executable"):
                        executable = Path(item["executable"])
            if result.returncode:
                raise ValueError(f"publisher build failed; inspect private log: {log}")
            if executable is None:
                raise ValueError("publisher build did not report a syncjetty executable")
            binary = binary_dir / "syncjetty"
            with tempfile.NamedTemporaryFile(dir=binary_dir, delete=False) as temporary:
                staging = Path(temporary.name)
            try:
                shutil.copyfile(executable, staging)
                staging.chmod(0o700)
                with staging.open("rb") as stream:
                    provenance["sha256"] = hashlib.file_digest(stream, "sha256").hexdigest()
                staging.replace(binary)
            finally:
                staging.unlink(missing_ok=True)
            with tempfile.NamedTemporaryFile(mode="w", dir=binary_dir, delete=False) as temporary:
                staging = Path(temporary.name)
                json.dump(provenance, temporary, sort_keys=True)
                temporary.write("\n")
            try:
                staging.replace(binary_dir / "provenance.json")
            finally:
                staging.unlink(missing_ok=True)
            if session:
                session.data["binary"] = str(binary)
                session.data["provenance"] = provenance
                session.save()
                live.write_keyring_shim(root)
            else:
                live.initialize(root, binary, "real-provider")
                session = live.Session(root)
                session.data["provenance"] = provenance
                session.save()
            desktop_socket(root)
    print(f"Prepared retained live environment: {root}")
    print("Expected test account: syncjetty@gmail.com; verify identity in the TUI.")
    print(f"For new activation or location reapproval use a dedicated empty directory: {profile / 'drive'}")
    print("No daemon started, consent performed, or additional permissions granted.")


def socket_entries(folder, names):
    return [name for name in names if stat.S_ISSOCK((Path(folder) / name).lstat().st_mode)]


def sync_tree(root):
    for path in root.rglob("*"):
        if path.is_file() and not path.is_symlink():
            with path.open("rb") as stream:
                os.fsync(stream.fileno())
    directories = [p for p in root.rglob("*") if p.is_dir() and not p.is_symlink()]
    for path in [*reversed(directories), root]:
        fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)


def adopt(profile, source):
    source = outside(source)
    root = profile / "run"
    with lock(profile / ".lock"), lock(source / ".lock"):
        session = live.Session(source)
        if session.data["kind"] != "real-provider":
            raise ValueError("adopt requires an explicitly selected real-provider session")
        stopped(session)
        if root.exists() or root.is_symlink() or source == profile or source in profile.parents:
            raise ValueError("destination must be new and outside the source session")
        if len(os.fsencode(root / "runtime/syncjetty/control.sock")) >= 108:
            raise ValueError("choose a shorter durable profile path")
        binary_dir = directory(profile / "bin")
        binary = binary_dir / "syncjetty"
        if binary.exists() or binary.is_symlink():
            raise ValueError("adoption requires an unused published binary path")
        # /tmp may be tmpfs: stage a complete copy before durable publication.
        staging = Path(tempfile.mkdtemp(prefix=".adopt-", dir=profile))
        try:
            shutil.copytree(source, staging, dirs_exist_ok=True, symlinks=True, ignore=socket_entries)
            shutil.copyfile(session.data["binary"], binary)
            binary.chmod(0o700)
            with binary.open("rb") as stream:
                os.fsync(stream.fileno())
            sync_tree(binary_dir)
            session.root = staging
            session.path = staging / "session.json"
            session.data["root"] = str(root)
            session.data["processes"] = {}
            session.data["binary"] = str(binary)
            session.save()
            live.write_keyring_shim(staging, session_root=root)
            sync_tree(staging)
            staging.rename(root)
            fd = os.open(profile, os.O_RDONLY | os.O_DIRECTORY)
            try:
                os.fsync(fd)
            finally:
                os.close(fd)
        finally:
            if staging.exists():
                shutil.rmtree(staging)
                binary.unlink(missing_ok=True)
        # Preserve the source until the complete destination has been published.
        shutil.rmtree(source)
    print(f"Adopted stopped live environment: {root}")
    print("Authorization identity, keyring namespace, permissions and evidence retained; no credentials exported.")
    print("Run prepare before starting. Reapprove the mount location in the TUI if its old path moved.")


def parser():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--profile", type=Path, default=Path(os.environ.get("XDG_STATE_HOME", Path.home() / ".local/state")) / "syncjetty-live")
    p.add_argument("--publisher", type=Path, default=Path(os.environ.get("XDG_CONFIG_HOME", Path.home() / ".config")) / "syncjetty/publisher.json")
    sub = p.add_subparsers(dest="command", required=True)
    sub.add_parser("prepare")
    command = sub.add_parser("provision")
    command.add_argument("--from-env", type=Path, required=True)
    command = sub.add_parser("adopt")
    command.add_argument("--session", type=Path, required=True)
    command = sub.add_parser("run")
    command.add_argument("args", nargs=argparse.REMAINDER)
    return p


def main(argv=None):
    os.umask(0o077)
    args = parser().parse_args(argv)
    try:
        if args.command == "provision":
            provision(args.publisher, args.from_env)
        else:
            profile = directory(args.profile)
            if args.command == "prepare":
                prepare(profile, args.publisher)
            elif args.command == "adopt":
                adopt(profile, args.session)
            else:
                if not (profile / "run/session.json").is_file():
                    raise ValueError("no retained environment; adopt an existing session or run prepare")
                if not args.args or args.args[0] == "init":
                    raise ValueError("run forwards retained-session actions only; fresh sessions must be explicit")
                return live.main(["--session", str(profile / "run"), *args.args])
        return 0
    except (Exception, KeyboardInterrupt) as error:
        # OS, JSON and build errors may include credential values: expose only our fixed guidance.
        if type(error) is ValueError:
            print(str(error), file=sys.stderr)
        else:
            print("Local live-test setup failed; inspect private configuration, paths and build.log. No values displayed.", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
