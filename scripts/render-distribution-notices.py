"""Render cargo-about's JSON and the installed Tauri JS runtime licenses."""

import json
import re
import sys
from collections import defaultdict
from pathlib import Path


REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"
COPIES = Path(__file__).resolve().parents[1] / "licenses/upstream"
PLACEHOLDER = re.compile(r"<(?:year|owner|copyright holders)>", re.IGNORECASE)
MIT_NOTICE = "Copyright (c) <year> <copyright holders>"

# These archives omit the repository license. Only use a copy checked against
# the exact revision recorded by cargo package in .cargo_vcs_info.json.
UPSTREAM = {
    ("BSD-3-Clause", "https://github.com/dropbox/rust-alloc-no-stdlib"): {
        "0a81fd6928ea3b33c8cd484aa4575d50ffb98012",
    },
    ("MIT", "https://github.com/OpenByteDev/dlopen2"): {
        "cc80e4a0a90d499b677fdf7743699b4b3a43a989",
    },
    ("MIT", "https://github.com/wravery/webview2-rs"): {
        "edc2caf886175ccaebe86078c9cfe1ae2a187328",
        "dffa41a8a46d3f5565eefbff2de57d38d399f158",
    },
    ("MIT", "https://github.com/madsmtm/objc2"): {
        "b4167b582b2f75f9a1be75495c41b765344fd03c",
        "8852b424193ca41602281b3d7540d7c8ed51e49a",
        "7b1abfd750a2cacaea71d6a56ecfb83cb7de560b",
        "8d214f5477365ffcbcbb7de058c86ed9a518efb7",
        "d7d2fa23ceaa5e6096c923b081040e5d81b3b9df",
    },
}


def normalize(text):
    return "\n".join(line.rstrip() for line in text.splitlines()).strip()


def read_license(path):
    text = normalize(path.read_text(encoding="utf-8"))
    if not text or PLACEHOLDER.search(text):
        raise ValueError(f"Missing or unresolved license text in {path}")
    return text


def resolve_template(crate, spdx, template):
    name = crate["name"]
    root = Path(crate["manifest_path"]).parent
    if spdx == "MIT":
        for filename in ("license-mit", "LICENSE-MIT", "LICENSE_MIT"):
            if (root / filename).is_file():
                return read_license(root / filename), ""
        if name == "dpi":
            return read_license(root / "LICENSE-LIBM-MIT"), ""
        if name == "minisign-verify":
            return read_license(root / "LICENSE"), ""
        if name == "brotli-decompressor":
            # The crate's LICENSE is BSD. context.rs carries its own MIT notice.
            source = (root / "src/context.rs").read_text(encoding="utf-8")
            notice = re.search(r"^// (Copyright .+)\n//\n// Distributed under MIT license\.", source, re.M)
            if notice:
                return template.replace(MIT_NOTICE, notice[1]), "src/context.rs"
    if name == "aws-lc-sys" and spdx in {"ISC", "BSD-3-Clause"}:
        return "See the complete aws-lc-sys upstream LICENSE below.", ""
    if name == "aws-lc-rs" and spdx == "ISC":
        text = read_license(root / "LICENSE")
        headers = sorted({
            line[3:]
            for path in (root / "src").rglob("*.rs")
            for line in path.read_text(encoding="utf-8").splitlines()
            if re.match(r"^// (?:Portions |Modifications )?Copyright ", line, re.I)
        })
        isc = text[text.index("ISC license\n"):]
        return isc + "\n\nAdditional notices from src/:\n" + "\n".join(headers), ""

    repository = crate.get("repository")
    revisions = UPSTREAM.get((spdx, repository))
    if revisions:
        revision = json.loads((root / ".cargo_vcs_info.json").read_text(encoding="utf-8"))["git"]["sha1"]
        if revision in revisions:
            url = f"{repository}/blob/{revision}/LICENSE"
            if repository == "https://github.com/madsmtm/objc2":
                # LICENSE.md links to the MIT terms without naming a copyright holder.
                note = "Upstream LICENSE.md supplies no copyright notice."
                return template.replace(MIT_NOTICE, note), url + ".md"
            return read_license(COPIES / (repository.split("/")[-1] + ".txt")), url
    raise ValueError(f"Check the upstream {spdx} notice for {name} {crate['version']}")


def group_licenses(report):
    groups = defaultdict(set)
    for entry in report["licenses"]:
        spdx = entry["id"]
        for item in entry["used_by"]:
            crate = item["crate"]
            if crate["source"] != REGISTRY:
                continue
            text, source = entry["text"], ""
            if PLACEHOLDER.search(text):
                text, source = resolve_template(crate, spdx, text)
                if PLACEHOLDER.search(text):
                    raise ValueError(f"Unresolved {spdx} notice for {crate['name']} {crate['version']}")
                if crate["name"] == "brotli-decompressor" and spdx == "MIT":
                    bsd = read_license(Path(crate["manifest_path"]).with_name("LICENSE"))
                    groups["BSD-3-Clause", bsd].add((crate["name"], crate["version"], ""))
            groups[spdx, text.rstrip()].add((crate["name"], crate["version"], source))
    return groups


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

report = json.load(sys.stdin)
for (spdx, text), packages in sorted(group_licenses(report).items()):
    print(f"\n{'=' * 72}\n{spdx}\n")
    for name, version, source in sorted(packages):
        print(f"{name} {version}: https://crates.io/api/v1/crates/{name}/{version}/download")
        if source:
            print(f"  License source: {source}")
    print()
    print(normalize(text))

for entry in report["crates"]:
    package = entry["package"]
    if package["name"] == "aws-lc-sys":
        # The crate's LICENSE also covers the bundled AWS-LC C sources.
        print(f"\n{'=' * 72}\naws-lc-sys {package['version']} — upstream LICENSE\n")
        print(read_license(Path(package["manifest_path"]).with_name("LICENSE")))
