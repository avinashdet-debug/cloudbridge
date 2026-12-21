"""Create a review copy of the manifests after verifying the signed installer."""
import hashlib
from pathlib import Path
import re
import sys
import tomllib

root = Path(__file__).resolve().parents[1]
version = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf8"))["package"]["version"]
installer = Path(sys.argv[1])
if installer.name != f"CloudBridge-Setup-v{version}.exe":
    raise SystemExit("Installer version mismatch")
out = Path(sys.argv[2])
out.mkdir(parents=True, exist_ok=False)
digest = hashlib.sha256(installer.read_bytes()).hexdigest().upper()
templates = list((root / "packaging/winget").glob("*.yaml"))
if len(templates) != 3:
    raise SystemExit("Expected three WinGet templates")
for template in templates:
    text = template.read_text(encoding="utf8")
    old = re.search(r"^PackageVersion: (\S+)$", text, re.M).group(1)
    text = text.replace(f"PackageVersion: {old}", f"PackageVersion: {version}")
    text = text.replace(f"v{old}", f"v{version}")
    if "ManifestType: installer" in text:
        text, count = re.subn(r"InstallerSha256: [A-Fa-f0-9]{64}", "InstallerSha256: " + digest, text)
        if count != 1 or installer.name not in text:
            raise SystemExit("Check installer template")
    (out / template.name).write_text(text, encoding="utf8")
