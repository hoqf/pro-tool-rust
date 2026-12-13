"""Publish a Pro Tool (Rust) update.

    python release.py "What changed"             build, sign and publish the next update (and add it to CHANGELOG.md)
    python release.py "What changed" --name 3    same, and from now on show it as version 3
    python release.py "What changed" --dry-run   everything except uploading (changes nothing here)

Each release gets the next hidden build number by itself (APP_BUILD in src/server.rs); copies of the app
offer an update when it's higher than theirs. The version name people see (APP_VERSION) only changes
when you pass --name.

Updates are signed with the private key in %USERPROFILE%\\.protool-release\\rust_signing_key.pem (kept OUTSIDE
this folder; its public half is UPDATE_PUBKEY in src/update.rs). Back it up and never share it: without it
you can't publish updates. Needs Rust (cargo), Python with `cryptography`, and the GitHub CLI (gh).
"""
import argparse, base64, datetime, hashlib, json, os, re, shutil, struct, subprocess, sys, tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
SERVER = os.path.join(HERE, "src", "server.rs")
UPDATE = os.path.join(HERE, "src", "update.rs")
CHANGELOG = os.path.join(HERE, "CHANGELOG.md")
KEY_FILE = os.path.join(os.path.expanduser("~"), ".protool-release", "rust_signing_key.pem")
APP_ASSET, SETUP_ASSET = "ProTool.exe", "ProToolSetup.exe"
MAGIC = b"PTRUSTPL"          # Setup finds the app it carries by this ending (see src/setup/main.rs)


def read(p):
    return open(p, encoding="utf-8").read()


def const(path, name):
    m = re.search(rf'^(?:pub )?const {name}: [^=]+= "?([^";]*)"?;', read(path), re.M)
    if not m:
        sys.exit(f"Couldn't find {name} in {os.path.basename(path)}")
    return m.group(1)


def set_build(build, name):
    s = read(SERVER)
    s = re.sub(r'^pub const APP_BUILD: u64 = \d+;', f'pub const APP_BUILD: u64 = {build};', s, count=1, flags=re.M)
    s = re.sub(r'^pub const APP_VERSION: &str = "[^"]*";', f'pub const APP_VERSION: &str = "{name}";', s, count=1, flags=re.M)
    open(SERVER, "w", encoding="utf-8", newline="").write(s)


def load_key():
    from cryptography.hazmat.primitives import serialization as s
    if not os.path.exists(KEY_FILE):
        sys.exit(f"No signing key at {KEY_FILE}.")
    key = s.load_pem_private_key(open(KEY_FILE, "rb").read(), password=None)
    pub = base64.b64encode(key.public_key().public_bytes(s.Encoding.Raw, s.PublicFormat.Raw)).decode()
    if pub != const(UPDATE, "UPDATE_PUBKEY"):
        sys.exit("The signing key doesn't match UPDATE_PUBKEY in src/update.rs - copies of the app would refuse this update.")
    return key


def build():
    """Release build with this PC's home folder replaced by ~ (otherwise the exe contains your user name)."""
    # RUSTFLAGS replaces .cargo/config.toml's flags, so the static C++ runtime is repeated here
    env = dict(os.environ, RUSTFLAGS=f"--remap-path-prefix={os.path.expanduser('~')}=~ -C target-feature=+crt-static")
    print("Building (about two minutes)...")
    if subprocess.run(["cargo", "build", "--release", "--bins"], cwd=HERE, env=env).returncode != 0:
        sys.exit("Build failed.")
    out = os.path.join(HERE, "target", "release")
    return os.path.join(out, "ProTool.exe"), os.path.join(out, "ProToolSetup.exe")


def private_strings(path):
    """Personal details that must never ship: this PC's user name and home folder."""
    home = os.path.expanduser("~")
    words = {os.path.basename(home), home, home.replace("\\", "/"), os.environ.get("USERNAME", "")}
    data = open(path, "rb").read().lower()
    return sorted({w for w in filter(None, words) for enc in ("utf-8", "utf-16-le") if w.lower().encode(enc) in data})


def sign(exe, bnum, name, notes, repo, tag, key):
    data = open(exe, "rb").read()
    m = {"version": str(bnum), "name": name, "notes": notes, "sha256": hashlib.sha256(data).hexdigest(),
         "size": len(data), "url": f"https://github.com/{repo}/releases/download/{tag}/{APP_ASSET}"}
    m["sig"] = base64.b64encode(key.sign(f"pro-tool-update\n{m['version']}\n{m['sha256']}\n{m['size']}".encode())).decode()
    return m


def add_to_changelog(label, notes):
    lines = [l.strip() for l in notes.splitlines() if l.strip()] or ["Pro Tool"]
    entry = f"## {label} - {datetime.date.today():%Y-%m-%d}\n" + "".join(
        (l if l.startswith("- ") else "- " + l) + "\n" for l in lines) + "\n"
    text = read(CHANGELOG) if os.path.exists(CHANGELOG) else "# Changelog\n\n"
    i = text.find("\n## ")
    text = text[:i + 1] + entry + text[i + 1:] if i >= 0 else text.rstrip() + "\n\n" + entry
    open(CHANGELOG, "w", encoding="utf-8").write(text)


def main():
    ap = argparse.ArgumentParser(description="Build, sign and publish a Pro Tool (Rust) update.")
    ap.add_argument("notes", nargs="?", default="", help="what changed (shown in the update prompt)")
    ap.add_argument("--name", help="new version name to show from now on, e.g. 3 (default: keep the current one)")
    ap.add_argument("--dry-run", action="store_true", help="build and sign, but don't upload")
    ap.add_argument("--out", help="folder for the built files (default: a temp folder)")
    a = ap.parse_args()
    if a.name is not None and not re.fullmatch(r"[0-9A-Za-z.\-]{0,20}", a.name):
        sys.exit("--name can only use letters, numbers, dots and dashes (up to 20)")
    key = load_key()
    repo = const(UPDATE, "UPDATE_REPO")
    current, old_build = const(SERVER, "APP_VERSION"), int(const(SERVER, "APP_BUILD"))
    bnum, name = old_build + 1, current if a.name is None else a.name
    title = f"Pro Tool Rust v{name}" if name else "Pro Tool Rust"
    tag, label = f"b{bnum}", (f"v{name} " if name else "") + f"build {bnum}"
    if not a.dry_run:
        if not shutil.which("gh"):
            sys.exit("GitHub CLI (gh) not found. Install it: winget install --id GitHub.cli")
        if subprocess.run(["gh", "release", "view", tag, "--repo", repo], capture_output=True).returncode == 0:
            sys.exit(f"Build {bnum} is already published - is APP_BUILD in src/server.rs behind GitHub?")

    set_build(bnum, name)
    try:
        app, setup_stub = build()
        out = a.out or tempfile.mkdtemp(prefix="protool-rust-release-")
        os.makedirs(out, exist_ok=True)
        up, setup = os.path.join(out, APP_ASSET), os.path.join(out, SETUP_ASSET)
        shutil.copyfile(app, up)
        appdata = open(up, "rb").read()
        with open(setup, "wb") as f:                     # Setup = the setup program + the app + its length + MAGIC
            f.write(open(setup_stub, "rb").read() + appdata + struct.pack("<Q", len(appdata)) + MAGIC)
        for f in (up, setup):                            # checked before anything leaves this PC
            leak = private_strings(f)
            if leak:
                sys.exit(f"Stopped: {os.path.basename(f)} contains {', '.join(map(repr, leak))} (personal info). Nothing was published.")
        manifest = sign(up, bnum, name, a.notes, repo, tag, key)
        mf = os.path.join(out, "latest.json")
        json.dump(manifest, open(mf, "w", encoding="utf-8"), indent=2)
    except BaseException:
        set_build(old_build, current)                    # leave the numbers as they were
        raise
    print(f"Built and signed {title} ({label}): app {len(appdata) / 1e6:.1f} MB, Setup {os.path.getsize(setup) / 1e6:.1f} MB")
    if a.dry_run:
        set_build(old_build, current)
        print(f"Dry run - nothing uploaded, nothing changed here. Files are in {out}")
        return

    print(f"Publishing to github.com/{repo} ...")
    body = ((a.notes or title) + f"\n\n**Download:** `{SETUP_ASSET}` below and run it - or, if you already have"
            " Pro Tool Rust, just open it and choose **Update now**.")
    if subprocess.run(["gh", "release", "create", tag, setup, up, mf, "--repo", repo, "--title", title, "--notes", body]).returncode != 0:
        set_build(old_build, current)
        sys.exit("Upload failed (see above). Nothing changed here. The build is still in " + out)
    add_to_changelog(label, a.notes)
    for cmd in (["git", "add", "src/server.rs", "CHANGELOG.md"], ["git", "commit", "-q", "-m", f"Release {label}"],
                ["git", "push", "-q", "origin", "main"]):
        if subprocess.run(cmd, cwd=HERE).returncode != 0:
            print("Published, but couldn't save the new build number to GitHub - commit and push src/server.rs yourself.")
            break
    print(f"Published {title} ({label}). Every copy will offer the update the next time it opens.")


if __name__ == "__main__":
    main()
