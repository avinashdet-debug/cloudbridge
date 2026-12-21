"""Check the build, source versions and optional release tag before packaging."""
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tomllib

root = Path(__file__).resolve().parents[1]
version = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf8"))["package"]["version"]
expected = f"cloudbridge {version}"
actual = subprocess.check_output([sys.argv[1], "--version"], text=True).strip()
if actual != expected:
    raise SystemExit(f"Expected {expected}, got {actual}")
for folder in ("extension", "extension-firefox"):
    manifest = json.loads((root / folder / "manifest.json").read_text(encoding="utf8"))
    if manifest["version"] != version or len(manifest["description"]) > 132:
        raise SystemExit(f"Invalid {folder} metadata")
installer = (root / "installer/CloudBridge.iss").read_text(encoding="utf8")
if not re.search(r'^#define MyAppVersion "' + re.escape(version) + '"$', installer, re.M):
    raise SystemExit("Installer version mismatch")
ref = os.getenv("GITHUB_REF", "")
if ref.startswith("refs/tags/") and ref != "refs/tags/v" + version:
    raise SystemExit("Tag does not match Cargo.toml")
print("Version checks passed", version)
