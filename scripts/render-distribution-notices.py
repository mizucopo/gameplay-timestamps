"""Render cargo-about's JSON and the installed Tauri JS runtime licenses."""

import json
import sys
from pathlib import Path


def read_license(path):
    return "\n".join(line.rstrip() for line in path.read_text(encoding="utf-8").splitlines()).strip()


print("""Gameplay Timestamps — third-party notices

The listed components are distributed under their respective terms.
System dependencies and FFmpeg are installed separately.
Links below identify the published source archives, including MPL-2.0 sources.
""")
npm = Path("node_modules/@tauri-apps/api")
version = json.loads((npm / "package.json").read_text(encoding="utf-8"))["version"]
print(f"@tauri-apps/api {version} — MIT")
print(f"Source: https://registry.npmjs.org/@tauri-apps/api/-/api-{version}.tgz\n")
print(read_license(npm / "LICENSE-MIT"))

updater = Path("node_modules/@tauri-apps/plugin-updater")
version = json.loads((updater / "package.json").read_text(encoding="utf-8"))["version"]
print(f"\n@tauri-apps/plugin-updater {version} — MIT OR Apache-2.0")
print(f"Source: https://registry.npmjs.org/@tauri-apps/plugin-updater/-/plugin-updater-{version}.tgz\n")
print(read_license(updater / "LICENSE.spdx"))

registry = "registry+https://github.com/rust-lang/crates.io-index"
report = json.load(sys.stdin)
licenses = sorted(report["licenses"], key=lambda item: (item["id"], item["text"]))
for license in licenses:
    packages = sorted(
        {
            (item["crate"]["name"], item["crate"]["version"])
            for item in license["used_by"]
            if item["crate"]["source"] == registry
        }
    )
    if not packages:
        continue
    print(f"\n{'=' * 72}\n{license['id']}\n")
    for name, version in packages:
        print(f"{name} {version}: https://crates.io/api/v1/crates/{name}/{version}/download")
    print()
    print("\n".join(line.rstrip() for line in license["text"].splitlines()).strip())

for entry in report["crates"]:
    package = entry["package"]
    if package["name"] == "aws-lc-sys":
        # The crate's LICENSE also covers the bundled AWS-LC C sources.
        print(f"\n{'=' * 72}\naws-lc-sys {package['version']} — upstream LICENSE\n")
        print(read_license(Path(package["manifest_path"]).with_name("LICENSE")))
