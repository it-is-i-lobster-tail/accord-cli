#!/usr/bin/env python3
"""Build and inspect local distribution artifacts. See README.md."""
import argparse
import datetime
import email.utils
import gzip
import hashlib
import io
import json
import os
import platform
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import urllib.parse
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
TOOLS = ("accord", "accordd")
TARGETS = {
    "aarch64-apple-darwin": ("Darwin", "arm64", "/usr/local/libexec/accord", "/usr/local/bin"),
    "x86_64-unknown-linux-gnu": ("Linux", "amd64", "/usr/lib/accord", "/usr/bin"),
    "aarch64-unknown-linux-gnu": ("Linux", "arm64", "/usr/lib/accord", "/usr/bin"),
}
LOCAL_MAINTAINER = "Accord local build <local@accord.invalid>"
PKG_ID = "com.accord.tools"


def run(args, *, cwd=ROOT, env=None):
    p = subprocess.run([str(a) for a in args], cwd=cwd, env=env, check=True,
                       stdout=subprocess.PIPE, text=True)
    return p.stdout.strip()


def fail(msg):
    raise ValueError(msg)


def version(manifest):
    contents = re.search(r"(?ms)^\[workspace\.package\]\s*\n(.*?)(?=^\[|\Z)", manifest)
    match = contents and re.search(r'(?m)^version\s*=\s*"([0-9]+\.[0-9]+\.[0-9]+)"', contents[1])
    if not match:
        fail("expected a numeric release version in [workspace.package]")
    return match[1]


def epoch():
    value = os.environ.get("SOURCE_DATE_EPOCH")
    if value is None:
        value = (run(["git", "show", "-s", "--format=%ct", "HEAD"])
                 if (ROOT / ".git").exists() else str(int((ROOT / "Cargo.lock").stat().st_mtime)))
    if not value.isdecimal() or int(value) > 0xffffffff:
        fail("SOURCE_DATE_EPOCH must be a Unix timestamp in the gzip range")
    return int(value)


def sha(path):
    h = hashlib.sha256()
    with path.open("rb") as f:
        for data in iter(lambda: f.read(1 << 20), b""):
            h.update(data)
    return h.hexdigest()


def digest(path):
    return {"name": path.name, "sha256": sha(path), "bytes": path.stat().st_size}


def output(path, build):
    # Publish only a complete directory. Never mix versions or overwrite files.
    path = path.absolute()
    if path.exists() or path.is_symlink():
        fail(f"output already exists: {path}")
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=path.parent) as temp:
        staging = Path(temp) / "out"
        staging.mkdir()
        build(staging)
        staging.rename(path)


def validate_binary(path, target, ver):
    system, arch, _, _ = TARGETS[target]
    with path.open("rb") as f:
        header = f.read(64)
    if system == "Darwin":
        valid = header[:4] == b"\xcf\xfa\xed\xfe" and header[4:8] == struct.pack("<I", 0x0100000C)
    else:
        machine = 62 if arch == "amd64" else 183
        valid = header[:6] == b"\x7fELF\x02\x01" and header[18:20] == struct.pack("<H", machine)
    if not valid:
        fail(f"{path.name}: expected a {target} executable")
    shown = run([path, "--version"])
    if shown != f"{path.name} {ver}":
        fail(f"{path.name}: got {shown!r}; expected version {ver}")


def normalize_payload(root, time):
    for p in [*sorted(root.rglob("*")), root]:
        if not p.is_symlink() and p.is_dir():
            p.chmod(0o755)
        os.utime(p, (time, time), follow_symlinks=False)


def https_pkg_url(url, name):
    p = urllib.parse.urlsplit(url)
    if (p.scheme != "https" or not p.hostname or p.netloc != p.hostname
            or p.query or p.fragment or not re.fullmatch(r"[A-Za-z0-9./_~-]+", p.path)
            or Path(p.path).name != name or ".." in p.path.split("/")):
        fail("--package-url must be a concrete HTTPS URL ending in the versioned package name")
    return url


def signing_key(key):
    if not key or not re.fullmatch(r"(?:[0-9A-Fa-f]{40}|[0-9A-Fa-f]{64})", key):
        fail("a full --gpg-key fingerprint is required in release mode")
    return key


def sign_gpg(path, key, clearsign=False):
    suffix = "InRelease" if clearsign else path.name + ".asc"
    out = path.with_name(suffix)
    run(["gpg", "--batch", "--armor", "--local-user", signing_key(key), "--digest-algo", "SHA256",
         "--output", out, "--clearsign" if clearsign else "--detach-sign", path])
    return out


def darwin(a, out, payload, binaries, ver):
    name = f"accord-{ver}-macos-arm64" + ("" if a.release else "-local") + ".pkg"
    archive = out / name
    if a.release:
        url = https_pkg_url(a.package_url, name)
        for p in binaries:
            run(["codesign", "--force", "--timestamp", "--options", "runtime", "--sign", a.app_identity, p])
            run(["codesign", "--verify", "--strict", p])
    else:
        url = (a.out.absolute() / name).as_uri()

    argv = ["pkgbuild", "--root", payload, "--install-location", "/", "--ownership", "recommended",
            "--identifier", PKG_ID, "--version", ver]
    if a.release:
        argv.extend(["--sign", a.installer_identity, "--timestamp"])
    run([*argv, archive], env={**os.environ, "COPYFILE_DISABLE": "1"})
    if a.release:
        result = json.loads(run(["xcrun", "notarytool", "submit", archive, "--keychain-profile",
                                 a.notary_profile, "--wait", "--output-format", "json"]))
        if result.get("status") != "Accepted":
            fail("notarization failed")
        run(["xcrun", "stapler", "staple", archive])
        run(["xcrun", "stapler", "validate", archive])
        run(["pkgutil", "--check-signature", archive])
    # Single-quoted Ruby literals keep local paths from being interpreted as Ruby.
    cask = out / "Casks" / "accord.rb"
    cask.parent.mkdir()
    ruby_url = url.replace("\\", "\\\\").replace("'", "\\'")
    cask.write_text(
        f'cask "accord" do\n  version "{ver}"\n  sha256 "{sha(archive)}"\n\n'
        f"  url '{ruby_url}'\n"
        '  name "Accord"\n  desc "Local orchestration CLI and daemon"\n'
        '  depends_on arch: :arm64\n\n'
        f'  pkg "{name}"\n  uninstall pkgutil: "{PKG_ID}"\nend\n'
    )
    return archive


def debian(a, out, temp, payload, binaries, ver, arch, time):
    debver = f"{ver}-1" if a.release else f"{ver}~local1-1"
    maintainer = a.maintainer or LOCAL_MAINTAINER
    if not re.fullmatch(r"[^<>\r\n]+ <[^<>\s@]+@[^<>\s@]+>", maintainer):
        fail("invalid Debian maintainer name and email")
    control = (f"Source: accord\nSection: devel\nPriority: optional\nMaintainer: {maintainer}\n\n"
               f"Package: accord\nArchitecture: {arch}\nDescription: Accord local CLI and daemon\n")
    metadata = payload / "DEBIAN"
    metadata.mkdir()
    # Resolve versioned runtime dependencies from the actual ELF pair.
    (temp / "debian/control").write_text(control)
    deps = run(["dpkg-shlibdeps", "-O", *(f"-e{p.relative_to(temp)}" for p in binaries)], cwd=temp)
    match = re.fullmatch(r"shlibs:Depends=(.+)", deps)
    if not match:
        fail("dpkg-shlibdeps did not return the runtime dependencies")
    (metadata / "control").write_text(
        f"Package: accord\nVersion: {debver}\nArchitecture: {arch}\nMaintainer: {maintainer}\n"
        f"Section: devel\nPriority: optional\nDepends: git, {match[1]}\n"
        "Description: Accord local orchestration CLI and daemon\n"
    )
    (metadata / "control").chmod(0o644)
    archive = out / f"accord_{debver}_{arch}.deb"
    normalize_payload(payload, time)
    run(["dpkg-deb", "--root-owner-group", "--uniform-compression", "-Zxz", "-z6",
         "--build", payload, archive], env={**os.environ, "SOURCE_DATE_EPOCH": str(time)})
    return archive


def build(a, out):
    system, arch, lib, bindir = TARGETS[a.target]
    machine = {"aarch64": "arm64", "arm64": "arm64", "x86_64": "amd64"}.get(platform.machine())
    if (platform.system(), machine) != (system, arch):
        fail(f"build on the native {a.target} OS and architecture (or matching emulated runner)")
    ver = version((ROOT / "Cargo.toml").read_text())
    time = epoch()
    if a.release:
        if system == "Darwin":
            if not all([a.app_identity, a.installer_identity, a.notary_profile, a.package_url]):
                fail("release requires --app-identity, --installer-identity, --notary-profile and --package-url")
            if not a.app_identity.startswith("Developer ID Application: ") or not a.installer_identity.startswith("Developer ID Installer: "):
                fail("expected Developer ID Application and Developer ID Installer identities")
        else:
            signing_key(a.gpg_key)
            if not a.maintainer:
                fail("release requires --maintainer")
    with tempfile.TemporaryDirectory(dir=out.parent) as workspace:
        temp = Path(workspace)
        if a.bin_dir:
            inputs = a.bin_dir.resolve(strict=True)
        else:
            # Isolate from stale binaries and alternate build profiles.
            target_dir = temp / "target"
            run(["cargo", "build", "--locked", "--release", "--target", a.target,
                 "--target-dir", target_dir, "-p", "accord", "-p", "accordd", "--bins"])
            inputs = target_dir / a.target / "release"
        payload = temp / "debian/accord" if system == "Linux" else temp / "payload"
        actual = payload / lib.lstrip("/")
        links = payload / bindir.lstrip("/")
        actual.mkdir(parents=True)
        links.mkdir(parents=True)
        binaries = []
        for name in TOOLS:
            source = inputs / name
            if source.is_symlink() or not source.is_file():
                fail(f"missing regular executable: {source}")
            dest = actual / name
            shutil.copyfile(source, dest)
            dest.chmod(0o755)
            validate_binary(dest, a.target, ver)
            (links / name).symlink_to(f"{lib}/{name}")
            binaries.append(dest)
        normalize_payload(payload, time)
        if system == "Darwin":
            package = darwin(a, out, payload, binaries, ver)
        else:
            package = debian(a, out, temp, payload, binaries, ver, arch, time)
        manifest = {
            "version": ver, "target": a.target, "mode": "release" if a.release else "local",
            "binaries": {p.name: {**digest(p), "installed_path": f"{lib}/{p.name}",
                                   "link": f"{bindir}/{p.name}"} for p in binaries},
            "package": digest(package), "lock_sha256": sha(ROOT / "Cargo.lock"),
        }
        record = out / "manifest.json"
        record.write_text(json.dumps(manifest, sort_keys=True, indent=2) + "\n")
        if system == "Linux" and a.release:
            sign_gpg(record, a.gpg_key)


def compressed(data, time):
    out = io.BytesIO()
    with gzip.GzipFile(fileobj=out, mode="wb", filename="", mtime=time) as gz:
        gz.write(data)
    return out.getvalue()


def verify_release_deb(path, keyring, ver, arch):
    manifest = path.with_name("manifest.json")
    run(["gpgv", "--keyring", keyring.resolve(strict=True), manifest.with_name("manifest.json.asc"), manifest])
    record = json.loads(manifest.read_text())
    targets = {"amd64": "x86_64-unknown-linux-gnu", "arm64": "aarch64-unknown-linux-gnu"}
    if (record.get("package") != digest(path) or record.get("mode") != "release"
            or record.get("target") != targets[arch] or record.get("version") != ver.removesuffix("-1")):
        fail(f"signed manifest does not describe {path.name}")


def apt(a, out):
    if a.release:
        signing_key(a.gpg_key)
        if not a.public_keyring:
            fail("release indexing requires --public-keyring with the authorized package signer")
    records = {}
    time = epoch()
    for path in sorted(a.packages.resolve(strict=True).rglob("*.deb")):
        meta = run(["dpkg-deb", "-f", path])
        name = run(["dpkg-deb", "-f", path, "Package"])
        arch = run(["dpkg-deb", "-f", path, "Architecture"])
        ver = run(["dpkg-deb", "-f", path, "Version"])
        release_version = re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+-1", ver)
        local_version = re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+~local1-1", ver)
        if name != "accord" or arch not in ("amd64", "arm64") or not (release_version if a.release else local_version):
            fail(f"ineligible package for this channel: {path.name}")
        if a.release:
            verify_release_deb(path, a.public_keyring, ver, arch)
        rel = Path("pool/main/a/accord") / f"accord_{ver}_{arch}.deb"
        dest = out / rel
        if dest.exists():
            fail(f"duplicate package version/architecture: {rel}")
        dest.parent.mkdir(exist_ok=True, parents=True)
        shutil.copyfile(path, dest)
        records.setdefault(arch, []).append(
            f"{meta}\nFilename: {rel.as_posix()}\nSize: {dest.stat().st_size}\nSHA256: {sha(dest)}\n\n"
        )
    if not records:
        fail("no Accord .deb packages found")
    if a.release and set(records) != {"amd64", "arm64"}:
        fail("the release channel needs both amd64 and arm64")
    dist = out / "dists/stable"
    hashes = []
    for arch, paragraphs in sorted(records.items()):
        folder = dist / f"main/binary-{arch}"
        folder.mkdir(parents=True)
        data = "".join(paragraphs).encode()
        for filename, blob in [("Packages", data), ("Packages.gz", compressed(data, time))]:
            index = folder / filename
            index.write_bytes(blob)
            hashes.append(f" {sha(index)} {len(blob)} {index.relative_to(dist).as_posix()}")
    date = email.utils.format_datetime(datetime.datetime.fromtimestamp(time, datetime.timezone.utc), usegmt=True)
    release = dist / "Release"
    release.write_text(
        f"Origin: Accord\nLabel: Accord\nSuite: stable\nCodename: stable\nDate: {date}\n"
        f"Architectures: {' '.join(sorted(records))}\nComponents: main\nSHA256:\n" + "\n".join(hashes) + "\n"
    )
    if a.release:
        sign_gpg(release, a.gpg_key, clearsign=True)
        sign_gpg(release, a.gpg_key).rename(dist / "Release.gpg")


def source(a, out):
    commit = run(["git", "rev-parse", "--verify", "--end-of-options", a.ref + "^{commit}"])
    ver = version(run(["git", "show", f"{commit}:Cargo.toml"]))
    run(["git", "cat-file", "-e", f"{commit}:Cargo.lock"])
    archive = out / f"accord-{ver}-source.tar.gz"
    with archive.open("xb") as dest, gzip.GzipFile(filename="", fileobj=dest, mode="wb", mtime=0) as gz:
        proc = subprocess.Popen(["git", "archive", "--format=tar", "--prefix", f"accord-{ver}/", commit],
                                cwd=ROOT, stdout=subprocess.PIPE)
        with proc.stdout:
            shutil.copyfileobj(proc.stdout, gz)
        if proc.wait():
            fail("git archive failed")
    (out / "manifest.json").write_text(json.dumps({"version": ver, "commit": commit, "source": digest(archive)},
                                                 indent=2, sort_keys=True) + "\n")


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    sub = cli.add_subparsers(dest="task", required=True)
    b = sub.add_parser("build")
    b.add_argument("--target", choices=sorted(TARGETS), required=True)
    b.add_argument("--bin-dir", type=Path)
    b.add_argument("--app-identity")
    b.add_argument("--installer-identity")
    b.add_argument("--notary-profile")
    b.add_argument("--package-url")
    b.add_argument("--maintainer")
    r = sub.add_parser("apt")
    r.add_argument("--packages", type=Path, required=True)
    r.add_argument("--public-keyring", type=Path)
    for p in [b, r]:
        p.add_argument("--release", action="store_true")
        p.add_argument("--gpg-key")
    s = sub.add_parser("source")
    s.add_argument("--ref", default="HEAD")
    for p in [b, r, s]:
        p.add_argument("--out", type=Path, required=True)
    a = cli.parse_args()
    output(a.out, lambda out: {"build": build, "apt": apt, "source": source}[a.task](a, out))


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, subprocess.CalledProcessError) as exc:
        sys.exit(f"accord packaging: {exc}")
