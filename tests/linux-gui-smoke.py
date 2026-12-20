"""Exercise the Linux application extracted by the shared PR/release workflow."""

import json
import os
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.error import HTTPError, URLError
from urllib.request import ProxyHandler, Request, build_opener


class ModelFixture(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path != "/v1/models" or self.headers.get("Authorization"):
            self.send_error(400)
            return
        response = json.dumps({"data": [{"id": "linux-discovered"}]}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(response)))
        self.end_headers()
        self.wfile.write(response)

    def do_POST(self):
        if self.path != "/v1/chat/completions" or self.headers.get("Authorization"):
            self.send_error(404)
            return
        payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if any(
            part.get("type") == "image_url"
            for message in payload["messages"]
            if isinstance(content := message["content"], list)
            for part in content
        ):
            self.server.received_model = payload.get("model")
            self.server.received_frame.set()
        response = json.dumps({"choices": [{"message": {"content": '{"events":[]}'}}]}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(response)))
        self.end_headers()
        self.wfile.write(response)


@contextmanager
def model():
    with ThreadingHTTPServer(("127.0.0.1", 0), ModelFixture) as server:
        server.received_frame = threading.Event()
        server.received_model = None
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield server
        finally:
            server.shutdown()
            thread.join()


def wait_for(description, condition, timeout=20):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        result = condition()
        if result:
            return result
        time.sleep(0.2)
    raise RuntimeError(f"Timed out waiting for {description}")


@contextmanager
def webview(executable, work, env):
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        port = listener.getsockname()[1]
    opener = build_opener(ProxyHandler({}))

    def request(method, path, data=None):
        command = Request(
            f"http://127.0.0.1:{port}{path}",
            data=json.dumps(data).encode() if data is not None else None,
            headers={"Content-Type": "application/json"},
            method=method,
        )
        try:
            with opener.open(command, timeout=30) as response:
                return json.load(response)["value"]
        except HTTPError as error:
            raise RuntimeError(f"WebDriver {method} {path}: {error.read().decode()}") from error

    def ready():
        try:
            return request("GET", "/status")["ready"]
        except URLError:
            return False

    driver = subprocess.Popen(
        ["WebKitWebDriver", "--host=127.0.0.1", f"--port={port}"],
        cwd=work,
        env={**env, "TAURI_WEBVIEW_AUTOMATION": "true"},
        start_new_session=True,
    )
    try:
        wait_for("WebKitWebDriver", ready)
        session = request(
            "POST",
            "/session",
            {"capabilities": {"alwaysMatch": {"webkitgtk:browserOptions": {"binary": str(executable)}}}},
        )["sessionId"]

        def session_request(method, path, data=None):
            return request(method, f"/session/{session}{path}", data)

        def execute(script, *args):
            return session_request("POST", "/execute/sync", {"script": script, "args": args})

        try:
            yield execute, session_request
        finally:
            session_request("DELETE", "")
    finally:
        try:
            os.killpg(driver.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        try:
            driver.wait(timeout=5)
        except subprocess.TimeoutExpired:
            os.killpg(driver.pid, signal.SIGKILL)
            driver.wait()


def focus_file_dialog():
    def gtk_dialog():
        windows = subprocess.run(
            ["xdotool", "search", "--onlyvisible", "--name", ".+"],
            capture_output=True,
            text=True,
            timeout=5,
            check=False,
        ).stdout.splitlines()
        for window in windows:
            kind = subprocess.check_output(
                ["xprop", "-id", window, "_NET_WM_WINDOW_TYPE"], text=True, timeout=5
            )
            if "_NET_WM_WINDOW_TYPE_DIALOG" in kind:
                return window
        return None

    window = wait_for("GTK file dialog", gtk_dialog)
    subprocess.run(["xdotool", "windowfocus", "--sync", window], check=True, timeout=5)


def enter_path(path):
    focus_file_dialog()
    subprocess.run(["xdotool", "key", "--clearmodifiers", "ctrl+l"], check=True, timeout=5)
    subprocess.run(["xdotool", "key", "--clearmodifiers", "ctrl+a"], check=True, timeout=5)
    subprocess.run(["xdotool", "type", "--clearmodifiers", "--", str(path)], check=True, timeout=5)
    # GTK resolves the typed path asynchronously before activating the default button.
    time.sleep(0.5)
    subprocess.run(["xdotool", "key", "--clearmodifiers", "Return"], check=True, timeout=5)


def escape_settings():
    # A synthetic keydown does not trigger the native dialog cancel event.
    subprocess.run(
        ["xdotool", "search", "--onlyvisible", "--name", "Gameplay Timestamps", "windowfocus", "--sync"],
        check=True,
        timeout=5,
    )
    subprocess.run(["xdotool", "key", "--clearmodifiers", "Escape"], check=True, timeout=5)


def verify_settings(execute, request, base_url):
    main = request("GET", "/window")
    config = Path(__file__).resolve().parents[1] / "src-tauri" / "tauri.conf.json"
    version = json.loads(config.read_text(encoding="utf-8"))["version"]

    def open_settings():
        execute("document.querySelector('#open-settings').click();")
        wait_for(
            "the modal settings form",
            lambda: execute("""
                const dialog = document.querySelector('#settings-dialog');
                if (!dialog.open || document.querySelector('#analysis-model').matches(':disabled')) {
                    return false;
                }
                const game = document.querySelector('#game');
                game.focus();
                return document.activeElement !== game;
            """),
        )
        if request("GET", "/window/handles") != [main]:
            raise RuntimeError("Settings opened another WebView")
        wait_for(
            f"the running app version {version}",
            lambda: execute("""
                const label = document.querySelector('#settings-dialog .gui-version');
                return label?.offsetHeight > 0 && label.innerText === arguments[0];
            """, f"v{version}"),
        )

    def edit_and_close(value):
        # Trigger Escape before the autosave debounce.
        execute(
            """
            const [value, base] = arguments;
            for (const [id, text] of [['analysis-model', value], ['analysis-base', base]]) {
                const field = document.getElementById(id);
                field.value = text;
                field.dispatchEvent(new Event('input', { bubbles: true }));
            }
            """,
            value,
            base_url,
        )
        escape_settings()
        wait_for(
            "focus restored to the settings button",
            lambda: execute("""
                return !document.querySelector('#settings-dialog').open &&
                    document.activeElement.id === 'open-settings';
            """),
        )

    saved_model = "linux-settings-smoke"
    open_settings()
    if not execute("""
        const dialog = document.querySelector('#settings-dialog');
        const header = dialog.querySelector('header');
        const close = header.querySelector('button');
        const version = dialog.querySelector('.gui-version');
        const top = header.getBoundingClientRect().top;
        const buttonTop = close.getBoundingClientRect().top;
        const versionTop = version.getBoundingClientRect().top;
        dialog.scrollTop = dialog.scrollHeight;
        const badge = version.getBoundingClientRect();
        const last = document.getElementById('delete-autosaves').getBoundingClientRect();
        return dialog.scrollTop > 0 && dialog.scrollWidth <= dialog.clientWidth &&
            header.getBoundingClientRect().top === top && close.getBoundingClientRect().top === buttonTop &&
            badge.top < versionTop && badge.top >= last.bottom && badge.bottom <= dialog.getBoundingClientRect().bottom;
    """):
        raise RuntimeError("Settings must scroll to the version while keeping the header and close button fixed")
    edit_and_close(saved_model)
    open_settings()
    if execute("return document.querySelector('#analysis-model').value;") != saved_model:
        raise RuntimeError("Settings did not restore the model saved on Escape")
    for field in ["ffmpeg-path", "ffprobe-path", "analysis-key"]:
        execute("document.getElementById('check-' + arguments[0]).click();", field)
        wait_for(
            f"a successful settings check for {field}",
            lambda: execute("""
                const result = document.getElementById(arguments[0] + '-result');
                return !result.hidden && result.textContent.includes('できました');
            """, field),
        )
    edit_and_close("")


def import_ready(execute):
    return execute("return document.querySelector('#load-text:enabled') !== null;")


def marker_rows(execute):
    return execute("""
        return Array.from(document.querySelectorAll('#markers .marker-row'), row =>
            Array.from(row.children, cell => cell.textContent));
    """)


def choose_text(execute, path):
    wait_for("the text import button", lambda: import_ready(execute))
    execute("document.querySelector('#load-text').click();")
    enter_path(path)


def verify_text_import(execute, video, output):
    def replace_prompt():
        return execute("return document.querySelector('#replace-markers').open;")

    wait_for("text export completion", lambda: import_ready(execute))
    execute("""
        document.querySelector('#markers .marker-row').click();
        document.querySelector('#reviewed').click();
        document.querySelector('#add').click();
    """)
    original = marker_rows(execute)
    if len(original) != 2 or original[0][2] != "✓":
        raise RuntimeError(f"Missing reviewed marker and new row before import: {original!r}")

    execute("document.querySelector('#load-text').click();")
    focus_file_dialog()
    subprocess.run(["xdotool", "key", "--clearmodifiers", "Escape"], check=True, timeout=5)
    wait_for("the cancelled file selection", lambda: import_ready(execute))
    if replace_prompt() or marker_rows(execute) != original:
        raise RuntimeError("Cancelling the file selection changed markers")

    for action in ("cancel", "escape"):
        choose_text(execute, output)
        wait_for("the replace-markers dialog", replace_prompt)
        if action == "cancel":
            execute("document.querySelector('#replace-markers button[value=cancel]').click();")
        else:
            subprocess.run(["xdotool", "key", "--clearmodifiers", "Escape"], check=True, timeout=5)
        wait_for("the cancelled replacement", lambda: import_ready(execute))
        if marker_rows(execute) != original:
            raise RuntimeError(f"Replacement changed markers after {action}")

    invalid = output.with_name("invalid.txt")
    for content, message in [
        (b"", "空"),
        ("0:00 動画開始\n無効な行\n".encode(), "形式"),
        ("0:00 動画開始\n0:04 範囲外\n".encode(), "再生範囲外"),
        (bytes([255]), "読み込めません"),
    ]:
        invalid.write_bytes(content)
        choose_text(execute, invalid)
        wait_for(
            "the text import error",
            lambda: execute("return document.querySelector('#status.error')?.textContent || '';"),
        )
        if message not in execute("return document.querySelector('#status').textContent;"):
            raise RuntimeError(f"Unexpected error importing {content!r}")
        if replace_prompt() or marker_rows(execute) != original:
            raise RuntimeError(f"Invalid import changed markers: {content!r}")

    choose_text(execute, output)
    wait_for("the replace-markers dialog", replace_prompt)
    execute("document.querySelector('#replace-markers button[value=confirm]').click();")
    wait_for("the confirmed replacement", lambda: import_ready(execute))
    imported = [["00:00:00.000", "動画開始", "", "手動"]]
    if marker_rows(execute) != imported:
        raise RuntimeError("Expected the imported rows without evidence or review flags")

    execute("document.querySelector('#open-video').click();")
    enter_path(video)
    wait_for(
        "the restored video and imported markers",
        lambda: import_ready(execute) and marker_rows(execute) == imported,
    )


def verify_long_text_import(execute, work):
    video = work / "long.mp4"
    output = work / "long.txt"
    subprocess.run(
        [
            "ffmpeg", "-nostdin", "-v", "error",
            "-f", "lavfi", "-i", "color=c=blue:s=160x90:r=2:d=3602",
            "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", str(video),
        ],
        check=True,
        timeout=20,
    )
    execute("document.querySelector('#open-video').click();")
    enter_path(video)
    wait_for(
        "metadata for the long recording",
        lambda: execute("return document.querySelector('#video').duration >= 3602;"),
    )
    execute("document.querySelector('#video').currentTime = 3601;")
    wait_for(
        "the position past one hour",
        lambda: execute("""
            const video = document.querySelector('#video');
            return !video.seeking && video.currentTime === 3601;
        """),
    )
    execute("""
        document.querySelector('#add').click();
        document.querySelector('#save-text').click();
    """)
    enter_path(output)
    wait_for("the long recording timestamp export", output.is_file)
    actual = output.read_text(encoding="utf-8")
    if actual != "1:00:01 場面の記録\n":
        raise RuntimeError(f"Unexpected timestamp export for the long recording: {actual!r}")

    wait_for("the completion of long recording export", lambda: import_ready(execute))
    execute("document.querySelector('#remove').click();")
    if marker_rows(execute):
        raise RuntimeError("Expected the marker list to be empty before direct import")

    choose_text(execute, output)
    expected = [["01:00:01.000", "場面の記録", "", "手動"]]
    wait_for(
        "direct import with no existing markers",
        lambda: import_ready(execute) and marker_rows(execute) == expected,
    )


def verify(executable, work, fixture):
    video = work / "recording.mp4"
    output = work / "timestamps.txt"
    subprocess.run(
        [
            "ffmpeg", "-nostdin", "-v", "error",
            "-f", "lavfi", "-i", "color=c=yellow:s=160x90:r=24:d=3",
            "-f", "lavfi", "-i", "sine=frequency=440:duration=3",
            "-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac", str(video),
        ],
        check=True,
        timeout=20,
    )
    search_command = work / "fixture search"
    search_command.write_text(
        "#!/bin/sh\ncat > \"$0.request\"\necho '{\"results\":[]}'\n", encoding="utf-8"
    )
    search_command.chmod(0o700)
    env = {
        **os.environ,
        # Stale values must be ignored even after clearing a setting.
        "GAMEPLAY_VLM_BASE": "http://127.0.0.1:1/v1",
        "GAMEPLAY_VLM_MODEL": "obsolete",
        "GAMEPLAY_VLM_API_KEY": "obsolete",
        "GAMEPLAY_SEARCH_COMMAND": "/bin/false",
        "XDG_CACHE_HOME": str(work / "cache"),
        "XDG_CONFIG_HOME": str(work / "config"),
        "XDG_DATA_HOME": str(work / "data"),
        "LC_ALL": "C.UTF-8",
    }
    with webview(executable, work, env) as (execute, request):
        wait_for("the settings gear", lambda: execute("return !!document.querySelector('#open-settings');"))
        verify_settings(execute, request, f"http://127.0.0.1:{fixture.server_port}/v1")
        # Emulate an old installation without offering the legacy field in the UI.
        settings = next((work / "config").rglob("settings.json"))
        values = json.loads(settings.read_text(encoding="utf-8"))
        values["searchCommand"] = str(search_command)
        settings.write_text(json.dumps(values), encoding="utf-8")
        execute("document.querySelector('#open-video').click();")
        enter_path(video)

        def preview_loaded():
            preview = execute("""
                const video = document.querySelector('#video');
                const status = document.querySelector('#status');
                return {
                    width: video.videoWidth,
                    error: video.error?.message || (status.classList.contains('error') && status.textContent),
                    url: video.currentSrc,
                };
            """)
            if preview["error"]:
                raise RuntimeError(f"Could not load video: {preview}")
            return preview["width"] == 160

        wait_for("the H.264 video preview", preview_loaded)
        execute("""
            document.querySelector('#video').muted = true;
            document.querySelector('#play').click();
        """)
        wait_for("video playback", lambda: execute("return document.querySelector('#video').currentTime > 0;"))
        if not execute("""
            const video = document.querySelector('#video');
            const volume = document.querySelector('#volume');
            const value = document.querySelector('#volume-value');
            if (volume.disabled || volume.value !== '100' || video.volume !== 1) return false;
            for (const percent of [60, 0, 100]) {
                volume.value = String(percent);
                volume.dispatchEvent(new Event('input', { bubbles: true }));
                if (Math.round(video.volume * 100) !== percent || value.value !== percent + '%') return false;
            }
            return volume.dispatchEvent(new KeyboardEvent('keydown', {
                key: 'ArrowRight', bubbles: true, cancelable: true,
            }));
        """):
            raise RuntimeError("Preview volume must follow the slider and keep its arrow keys")
        position = execute("""
            document.querySelector('#open-settings').click();
            const video = document.querySelector('#video');
            return video.paused && video.currentTime;
        """)
        execute("document.querySelector('#settings-dialog .gui-close').click();")
        wait_for("settings to close", lambda: execute("return !document.querySelector('#settings-dialog').open;"))
        if not position or execute("return document.querySelector('#video').currentTime;") != position:
            raise RuntimeError("Opening settings did not preserve the video position")
        execute("""
            const title = document.querySelector('#game');
            title.value = 'Linux CI';
            title.dispatchEvent(new Event('input', { bubbles: true }));
            document.querySelector('#analyze').click();
        """)

        def analysis_done():
            status = execute("return document.querySelector('#status').textContent;")
            if "失敗" in status:
                raise RuntimeError(status)
            return "解析完了" in status

        wait_for("analysis completion", analysis_done, timeout=60)
        markers = execute("return document.querySelector('#markers').textContent;")
        if "動画開始" not in markers or not fixture.received_frame.is_set():
            raise RuntimeError(f"Missing decoded evidence frame or opening timestamp: {markers!r}")
        if fixture.received_model != "linux-discovered":
            raise RuntimeError("Clearing the model setting did not enable model discovery")
        if search_command.with_suffix(".request").exists():
            raise RuntimeError("A legacy dictionary search command was executed")
        execute("""
            document.querySelector('#markers .marker-row').click();
            const heading = document.querySelector('#heading');
            heading.focus();
            heading.value = '入力途中';
            document.querySelector('#open-settings').click();
        """)
        escape_settings()
        wait_for("return to the editor", lambda: execute("return !document.querySelector('#settings-dialog').open;"))
        if not execute("""
            const heading = document.querySelector('#heading');
            heading.dispatchEvent(new KeyboardEvent('keydown', {key: 'Escape', repeat: true}));
            const preserved = heading.value === '入力途中';
            heading.dispatchEvent(new KeyboardEvent('keydown', {key: 'Escape'}));
            return preserved && heading.value === '動画開始';
        """):
            raise RuntimeError("Escape did not preserve the draft until explicitly cancelled")
        execute("document.querySelector('#save-text').click();")
        enter_path(output)
        wait_for("the exported timestamp file", output.is_file)
        saved = output.read_text(encoding="utf-8")
        if saved != "0:00 動画開始\n":
            raise RuntimeError(f"Unexpected timestamp export: {saved!r}")
        verify_text_import(execute, video, output)
        verify_long_text_import(execute, work)
    print("Verified Linux settings, MP4 preview, frame analysis, TXT export and import, and restored markers.")


if __name__ == "__main__":
    executable = Path(sys.argv[1]).resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="gameplay-linux-smoke-") as directory, model() as fixture:
        verify(executable, Path(directory), fixture)
