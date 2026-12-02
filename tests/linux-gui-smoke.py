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
    def do_POST(self):
        if self.path != "/v1/chat/completions":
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


def enter_path(path):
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
    subprocess.run(["xdotool", "key", "--clearmodifiers", "ctrl+l"], check=True, timeout=5)
    subprocess.run(["xdotool", "key", "--clearmodifiers", "ctrl+a"], check=True, timeout=5)
    subprocess.run(["xdotool", "type", "--clearmodifiers", "--", str(path)], check=True, timeout=5)
    # GTK resolves the typed path asynchronously before activating the default button.
    time.sleep(0.5)
    subprocess.run(["xdotool", "key", "--clearmodifiers", "Return"], check=True, timeout=5)


def verify_settings(execute, request):
    main = request("GET", "/window")

    def open_settings():
        def gear_ready():
            return execute("""
                if (!document.body.inert) {
                    document.querySelector('#open-settings').click();
                    return false;
                }
                const game = document.querySelector('#game');
                game.focus();
                return document.activeElement !== game;
            """)

        wait_for("the inert main window", gear_ready)
        settings = wait_for(
            "the settings WebView",
            lambda: next(
                (handle for handle in request("GET", "/window/handles") if handle != main), None
            ),
        )
        request("POST", "/window", {"handle": settings})
        wait_for(
            "the loaded settings form",
            lambda: execute("return document.querySelector('#analysis-model:enabled') !== null;"),
        )
        return settings

    def edit_and_close(settings, value):
        # Dispatch Escape in the same task as the input change, before the autosave debounce.
        execute(
            """
            const model = document.querySelector('#analysis-model');
            const value = arguments[0];
            setTimeout(() => {
                model.value = value;
                model.dispatchEvent(new Event('input', { bubbles: true }));
                model.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
            }, 0);
            """,
            value,
        )
        wait_for(
            "the settings window to close",
            lambda: settings not in request("GET", "/window/handles"),
        )
        request("POST", "/window", {"handle": main})
        wait_for(
            "focus restored to the settings button",
            lambda: execute(
                "return !document.body.inert && document.activeElement.id === 'open-settings';"
            ),
        )

    saved_model = "linux-settings-smoke"
    edit_and_close(open_settings(), saved_model)
    settings = open_settings()
    if execute("return document.querySelector('#analysis-model').value;") != saved_model:
        raise RuntimeError("The settings window did not restore the model saved on Escape")
    edit_and_close(settings, "")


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
    env = {
        **os.environ,
        "GAMEPLAY_VLM_BASE": f"http://127.0.0.1:{fixture.server_port}/v1",
        "GAMEPLAY_VLM_MODEL": "linux-smoke",
        "XDG_CACHE_HOME": str(work / "cache"),
        "XDG_CONFIG_HOME": str(work / "config"),
        "XDG_DATA_HOME": str(work / "data"),
        "LC_ALL": "C.UTF-8",
    }
    with webview(executable, work, env) as (execute, request):
        wait_for("the application controls", lambda: execute("return !!document.querySelector('#open-video');"))
        verify_settings(execute, request)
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
        execute("document.querySelector('#video').pause();")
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
        if fixture.received_model != env["GAMEPLAY_VLM_MODEL"]:
            raise RuntimeError("Clearing the model setting did not restore the environment model")
        execute("document.querySelector('#save-text').click();")
        enter_path(output)
        wait_for("the exported timestamp file", output.is_file)
        saved = output.read_text(encoding="utf-8")
        if saved != "0:00 動画開始\n":
            raise RuntimeError(f"Unexpected timestamp export: {saved!r}")
    print("Verified Linux settings, MP4 preview, frame analysis, timestamp display and TXT export.")


if __name__ == "__main__":
    executable = Path(sys.argv[1]).resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="gameplay-linux-smoke-") as directory, model() as fixture:
        verify(executable, Path(directory), fixture)
