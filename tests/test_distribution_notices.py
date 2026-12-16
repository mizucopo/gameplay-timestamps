"""Exercise the distribution notice renderer with cargo-about shaped inputs."""

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
TEMPLATE = "MIT License\n\nCopyright (c) <year> <copyright holders>\n\nPermission is hereby granted"


class DistributionNotices(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)

    def crate(self, name, repository=None, revision=None):
        folder = self.root / name
        folder.mkdir()
        if revision:
            (folder / ".cargo_vcs_info.json").write_text(json.dumps({"git": {"sha1": revision}}))
        return {
            "name": name,
            "version": "1.0.0",
            "manifest_path": str(folder / "Cargo.toml"),
            "source": "registry+https://github.com/rust-lang/crates.io-index",
            "repository": repository,
        }

    def render(self, *crates, spdx="MIT", text=TEMPLATE):
        entry = {"id": spdx, "text": text, "used_by": [{"crate": c} for c in crates]}
        return subprocess.run(
            [sys.executable, "-I", "scripts/render-distribution-notices.py"],
            cwd=ROOT,
            input=json.dumps({"licenses": [entry], "crates": [{"package": c} for c in crates]}),
            text=True,
            capture_output=True,
        )

    def test_resolves_each_archive_before_grouping_and_preserves_order(self):
        crates = [self.crate(name) for name in ("windows-sys", "windows-link", "plugin")]
        for name in ("windows-sys", "windows-link"):
            (self.root / name / "license-mit").write_text("Copyright (c) Microsoft Corporation.")
        (self.root / "plugin/LICENSE_MIT").write_text("Copyright (c) Plugin authors")
        result = self.render(*crates)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, self.render(*reversed(crates)).stdout)
        self.assertNotIn("<year>", result.stdout)
        groups = result.stdout.split("=" * 72)
        microsoft = next(g for g in groups if "windows-sys 1.0.0:" in g)
        self.assertIn("windows-link 1.0.0:", microsoft)
        self.assertIn("Microsoft Corporation.", microsoft)
        self.assertNotIn("plugin 1.0.0:", microsoft)
        self.assertIn("Plugin authors", next(g for g in groups if "plugin 1.0.0:" in g))

    def test_only_uses_verified_upstream_revisions(self):
        repo = "https://github.com/OpenByteDev/dlopen2"
        revision = "cc80e4a0a90d499b677fdf7743699b4b3a43a989"
        result = self.render(self.crate("dlopen2", repo, revision))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"{repo}/blob/{revision}/LICENSE", result.stdout)
        self.assertIn("Copyright (c) 2017 Szymon Wieloch", result.stdout)
        changed = self.render(self.crate("dlopen2_derive", repo, "0" * 40))
        self.assertNotEqual(changed.returncode, 0)
        self.assertIn("dlopen2_derive 1.0.0", changed.stderr)

    def test_rejects_unknown_templates_and_unresolved_files(self):
        crate = self.crate("unknown")
        for spdx in ("BSD-3-Clause", "ISC"):
            result = self.render(crate, spdx=spdx, text="Copyright <year> <owner>")
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("unknown 1.0.0", result.stderr)
        (self.root / "unknown/license-mit").write_text(TEMPLATE)
        self.assertNotEqual(self.render(crate).returncode, 0)

    def test_checked_in_notices(self):
        text = (ROOT / "licenses/THIRD-PARTY-NOTICES.txt").read_text(encoding="utf-8")
        self.assertNotRegex(text, r"(?i)<(year|owner|copyright holders)>")
        self.assertIn("Copyright [yyyy] [name of copyright owner]", text)
        for name in ("windows-sys", "windows-link"):
            groups = [
                group for group in text.split("=" * 72)
                if group.startswith("\nMIT\n") and f"\n{name} " in group
            ]
            self.assertTrue(groups, name)
            for group in groups:
                self.assertIn("Copyright (c) Microsoft Corporation.", group)


if __name__ == "__main__":
    unittest.main()
