"""DroidHub adapter for agent-flow. Run from the checkout root."""
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import urllib.request

REPO = "pazrabi/droidhub-desktop"
ROOT = Path.cwd()
PYTHON = ROOT / ".venv/bin/python"


def run(*args):
    subprocess.run(args, check=True)


def output(*args):
    return subprocess.check_output(args, text=True).strip()


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def version(text):
    return re.search(r'^__version__ = "([0-9]+\.[0-9]+\.[0-9]+)"', text, re.M)[1]


def bump():
    old = version(output("git", "show", "FETCH_HEAD:desktop/__init__.py"))
    current = version(Path("desktop/__init__.py").read_text())
    prefix, patch = old.rsplit(".", 1)
    new = f"{prefix}.{int(patch) + 1}" if old == current else current
    require(tuple(map(int, new.split("."))) > tuple(map(int, old.split("."))), "Version must increase")
    for filename, key in [("desktop/__init__.py", "__version__"), ("pyproject.toml", "version")]:
        path = Path(filename)
        text = path.read_text()
        line = f'{key} = "{current}"'
        require(text.count(line) == 1, f"Version mismatch in {path}")
        path.write_text(text.replace(line, f'{key} = "{new}"'))


def github(path, method="GET", data=None):
    cred = subprocess.check_output(["git", "credential", "fill"], text=True,
                                   input="protocol=https\nhost=github.com\n\n")
    token = dict(line.split("=", 1) for line in cred.splitlines() if "=" in line)["password"]
    upload = isinstance(data, bytes)
    host = "uploads.github.com" if upload else "api.github.com"
    headers = {"Authorization": "Bearer " + token,
               "Content-Type": "application/zip" if upload else "application/json"}
    body = data if upload or data is None else json.dumps(data).encode()
    request = urllib.request.Request(f"https://{host}/repos/{REPO}/{path}", body, headers, method=method)
    with urllib.request.urlopen(request, timeout=300) as response:
        return json.load(response)


def build(folder):
    installed = Path.home() / "Applications/DroidHub.app/Contents"
    ids = re.findall(r'\b[A-F0-9]{40}\b', output("security", "find-identity", "-v", "-p", "codesigning"))
    require(len(ids) == 1, "Expected one valid signing identity")
    app = folder / "dist/DroidHub.app"
    run(PYTHON, "-m", "desktop.package_macos", "--scrcpy-dir", installed / "Resources/tools",
        "--dist-dir", app.parent, "--work-dir", folder / "work", "--signing-identity", ids[0],
        "--hub-client-library", Path.home() / ".local/share/agent-flow/macos_hub_xpc_client.dylib")
    run(PYTHON, "scripts/verify_desktop_macos.py", app)
    info = folder / "manifest.json"
    info.write_text(output(app / "Contents/MacOS/DroidHub", "--build-info"))
    run(PYTHON, "-m", "desktop.build_metadata", info)
    return app


def publish(tag, sha, folder):
    run("git", "fetch", "origin", "--tags")
    if tag not in output("git", "tag").splitlines():
        run("git", "tag", tag, sha)
        run("git", "push", "origin", "refs/tags/" + tag)
    require(output("git", "rev-list", "-1", tag) == sha, "Tag collision")
    release = next((r for r in github("releases?per_page=100") if r["tag_name"] == tag), None)
    if release is None:
        release = github("releases", "POST", {"tag_name": tag, "name": tag, "draft": True})
    endpoint = "releases/" + str(release["id"])
    archive = folder / f"DroidHub-{tag[1:]}-macos-arm64.zip"
    asset = next((a for a in release["assets"] if a["name"] == archive.name), None)
    if not asset:
        app = build(folder / "final")
        run("ditto", "-c", "-k", "--keepParent", app, archive)
        data = archive.read_bytes()
        digest = "sha256:" + hashlib.sha256(data).hexdigest()
        github(endpoint + "/assets?name=" + archive.name, "POST", data)
        asset = next(a for a in github(endpoint)["assets"] if a["name"] == archive.name)
        require(asset.get("digest") == digest, "GitHub digest mismatch")
    require((asset.get("digest") or "").startswith("sha256:"), "Missing digest")
    if release["draft"]:
        release = github(endpoint, "PATCH", {"draft": False, "body": archive.name + " " + asset["digest"]})
    print(release["html_url"])


def release(branch, folder):
    require(sys.platform == "darwin", "Release on Mac only")
    run("git", "clone", "-q", f"https://github.com/{REPO}.git", folder / "src")
    os.chdir(folder / "src")
    head = output("git", "rev-parse", "origin/" + branch)
    require(head == os.environ.get("FLOW_SHA", head), "Branch changed")
    base = output("git", "rev-parse", "origin/main")
    pulls = github(f"pulls?state=all&base=main&head=pazrabi:{branch}")
    pr = next((p for p in pulls if p["head"]["sha"] == head and p["merged_at"]), None)
    run("git", "switch", "--detach", head)
    tag = "v" + version(Path("desktop/__init__.py").read_text())
    if pr:
        merged = pr["merge_commit_sha"]
    else:
        run("git", "merge-base", "--is-ancestor", base, head)
        require(tag not in output("git", "tag").splitlines(), "Version already released")
        run(PYTHON, "-X", "faulthandler", "-m", "pytest", "-q")
        build(folder / "preflight")
        require(not output("git", "status", "--porcelain", "-uno"), "Checks modified sources")
        pr = next((p for p in pulls if p["state"] == "open"), None)
        if not pr:
            pr = github("pulls", "POST", {"head": branch, "base": "main",
                        "title": output("git", "log", "-1", "--format=%s")})
        require(github("commits/main")["sha"] == base, "main changed during tests")
        result = github(f"pulls/{pr['number']}/merge", "PUT", {"sha": head, "merge_method": "merge"})
        require(result["merged"], "PR merge failed")
        merged = result["sha"]
    run("git", "fetch", "origin", "main")
    run("git", "switch", "--detach", merged)
    require(output("git", "rev-parse", "HEAD^{tree}") == output("git", "rev-parse", head + "^{tree}"),
            "Merged tree differs from tested tree")
    publish(tag, merged, folder)
    run("git", "push", "--force-with-lease=refs/heads/" + branch + ":" + head, "origin", ":" + branch)


if __name__ == "__main__":
    if sys.argv[1] == "bump":
        bump()
    elif sys.argv[1] == "release":
        with tempfile.TemporaryDirectory() as tmp:
            release(sys.argv[2], Path(tmp))
