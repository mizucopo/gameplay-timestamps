"""Render the copyright notices from the Rust toolchain used to build the ZIP."""

import sys
from html.parser import HTMLParser
from pathlib import Path


class CopyrightDocument(HTMLParser):
    def __init__(self):
        super().__init__()
        self.in_body = False
        self.body_parts = []

    def handle_starttag(self, tag, attrs):
        if tag == "body":
            self.in_body = True

    def handle_endtag(self, tag):
        if tag == "body":
            self.in_body = False

    def handle_data(self, data):
        if self.in_body:
            self.body_parts.append(data)


notice = Path(sys.argv[1]) / "share/doc/rust/COPYRIGHT-library.html"
parser = CopyrightDocument()
parser.feed(notice.read_text(encoding="utf-8"))
document = "".join(parser.body_parts)
if "Copyright notices for The Rust Standard Library" not in document:
    raise SystemExit(f"Could not read the Rust standard library notices: {notice}")
# Git Bash redirects the notice to a file, where Python can default to a Windows code page.
sys.stdout.reconfigure(encoding="utf-8", newline="\n")
print(f"\n{'=' * 72}\n")
print("\n".join(line.rstrip() for line in document.strip().splitlines()))
