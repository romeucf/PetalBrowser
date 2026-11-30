"""Windows fixture-proxy replay driver for petal-bench protocol 1."""
import argparse
import ctypes as c
from ctypes import wintypes as w
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Thread
import time
from urllib.parse import urlsplit

user = c.WinDLL("user32", use_last_error=True)
kernel = c.WinDLL("kernel32")
send = user.SendMessageW
send.argtypes = (w.HWND, w.UINT, w.WPARAM, w.LPARAM)
send.restype = w.LPARAM
user.FindWindowExW.argtypes = (w.HWND, w.HWND, w.LPCWSTR, w.LPCWSTR)
user.FindWindowExW.restype = w.HWND
visit_t = c.WINFUNCTYPE(w.BOOL, w.HWND, w.LPARAM)
user.EnumWindows.argtypes = (visit_t, w.LPARAM)
user.GetWindowThreadProcessId.argtypes = (w.HWND, c.POINTER(w.DWORD))
user.PostMessageW.argtypes = (w.HWND, w.UINT, w.WPARAM, w.LPARAM)
kernel.OpenProcess.argtypes = (w.DWORD, w.BOOL, w.DWORD)
kernel.OpenProcess.restype = w.HANDLE
kernel.WaitForSingleObject.argtypes = (w.HANDLE, w.DWORD)
kernel.CloseHandle.argtypes = (w.HANDLE,)


def http_fixture(text):
    return re.sub(r"https://([\w.-]+\.test)(?=/)", r"http://\1", text)


def reply(event, **fields):
    print(json.dumps(dict(protocol=1, event=event, **fields)), flush=True)


class Trial:
    def __init__(self, paths, profile):
        self.paths = paths
        self.profile = profile
        self.browser = None
        self.server = None
        self.urls = {}
        self.requests = 0
        self.ads = 0
        self.loaded = set()

    def start_proxy(self, responses):
        responses = {http_fixture(row["url"]): row for row in responses}
        trial = self

        class Proxy(BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass

            def do_CONNECT(self):
                trial.requests += 1
                self.send_error(403)

            def do_GET(self):
                trial.requests += 1
                parsed = urlsplit(self.path)
                original = self.path.replace("/__petal_ready/", "/", 1)
                if parsed.path.startswith("/__petal_ready/") and original in responses:
                    trial.loaded.add(original)
                    self.send_response(204)
                    self.end_headers()
                    return
                row = responses.get(self.path)
                if row is None:
                    self.send_error(404)
                    return
                if parsed.hostname == "ads.petal-bench.test":
                    trial.ads += 1
                body = http_fixture(row["body"])
                if row["content_type"].startswith("text/html"):
                    marker = json.dumps("/__petal_ready" + parsed.path)
                    body += f"<script>addEventListener('load',()=>fetch({marker}))</script>"
                    body += "<div style='height:1200px'></div><div id='petal-offset'></div>"
                    body += "<script>addEventListener('hashchange',()=>scrollTo(0,Number(location.hash.slice(14))));</script>"
                body = body.encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", row["content_type"])
                self.send_header("Cache-Control", "no-store")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                try:
                    self.wfile.write(body)
                except (BrokenPipeError, ConnectionAbortedError, ConnectionResetError):
                    pass

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Proxy)
        Thread(target=self.server.serve_forever, daemon=True).start()

    def find_window(self, name):
        found = []

        @visit_t
        def visit(hwnd, _):
            pid = w.DWORD()
            user.GetWindowThreadProcessId(hwnd, c.byref(pid))
            if pid.value == self.browser.pid:
                cls = c.create_unicode_buffer(100)
                user.GetClassNameW(hwnd, cls, len(cls))
                if cls.value == name:
                    found.append(hwnd)
            return True

        user.EnumWindows(visit, 0)
        return next(iter(found), None)

    def wait(self, condition, detail):
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            if self.browser.poll() is not None:
                raise RuntimeError(f"browser exited while {detail}")
            dialog = self.find_window("#32770")
            if dialog:
                control = user.FindWindowExW(dialog, None, "Static", None)
                texts = []
                while control:
                    message = c.create_unicode_buffer(2048)
                    send(control, 13, len(message), c.addressof(message))
                    if message.value:
                        texts.append(message.value)
                    control = user.FindWindowExW(dialog, control, "Static", None)
                if texts:
                    raise RuntimeError(f"Petal dialog while {detail}: {' '.join(texts)}")
            value = condition()
            if value:
                return value
            time.sleep(0.04)
        raise RuntimeError(f"timed out {detail}")

    def address(self):
        text = c.create_unicode_buffer(2048)
        send(self.edit, 13, len(text), c.addressof(text))
        return text.value

    def navigate(self, url):
        text = c.create_unicode_buffer(url)
        send(self.edit, 12, 0, c.addressof(text))
        user.PostMessageW(self.edit, 0x100, 13, 0)

    def chord(self, key, shift=False):
        thread = user.GetWindowThreadProcessId(self.hwnd, None)
        caller = kernel.GetCurrentThreadId()
        if not user.AttachThreadInput(caller, thread, True):
            raise c.WinError(c.get_last_error())
        keys = (c.c_ubyte * 256)()
        user.GetKeyboardState(keys)
        saved = bytes(keys)
        try:
            keys[17], keys[16], keys[18] = 128, 128 if shift else 0, 0
            user.SetKeyboardState(keys)
            send(self.hwnd, 0x100, key, 0)
        finally:
            user.SetKeyboardState((c.c_ubyte * 256).from_buffer_copy(saved))
            user.AttachThreadInput(caller, thread, False)
        user.PostMessageW(self.hwnd, 0, 0, 0)

    def activate(self, tab):
        order = list(self.urls)
        for _ in range(len(order)):
            if self.active == tab:
                return
            next_tab = order[(order.index(self.active) + 1) % len(order)]
            self.chord(9)
            self.wait(lambda: self.address().split("#")[0] == self.urls[next_tab],
                      f"activating tab {next_tab}")
            self.active = next_tab
        raise ValueError(f"unknown tab {tab}")

    def prepare(self, request):
        workload = request["workload"]
        matrix = request["case"]["matrix"]
        filtering = matrix == "adblock-on"
        self.start_proxy(workload["responses"])
        if filtering and workload["responses"]:
            rules = self.profile / "rules.txt"
            rules.write_text("||ads.petal-bench.test^\n", encoding="ascii")
            # Disposable key for synthetic fixture rules.
            subprocess.run([
                self.paths.compiler, "--input", rules, "--output-dat", self.profile / "Petal/filters.dat",
                "--signing-key-hex", "01" * 32, "--write-public-key", self.profile / "Petal/filters.pub",
            ], check=True, stdout=sys.stderr)
        env = dict(os.environ, LOCALAPPDATA=str(self.profile),
                   WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=f"--proxy-server=127.0.0.1:{self.server.server_port}")
        self.browser = subprocess.Popen([self.paths.browser], env=env, stdout=sys.stderr)
        self.hwnd = self.wait(lambda: self.find_window("PetalChromeWnd"), "finding native Home")
        self.edit = self.wait(lambda: user.FindWindowExW(self.hwnd, None, "Edit", None),
                              "finding the address bar")
        for action in workload["actions"]:
            kind = action["action"]
            if kind == "open-native-home":
                continue
            tab = action["tab_id"]
            if kind == "open-tab":
                if self.urls:
                    self.chord(ord("T"))
                    self.wait(lambda: not self.address(), "opening a tab")
                if filtering:
                    self.chord(ord("B"), shift=True)
                self.urls[tab] = http_fixture(action["url"])
                self.active = tab
                self.navigate(self.urls[tab])
            elif kind == "await-load":
                self.wait(lambda: self.urls[tab] in self.loaded, f"loading tab {tab}")
            elif kind == "activate-tab":
                self.activate(tab)
            elif kind == "scroll-tab":
                self.navigate(self.urls[tab] + f"#petal-scroll-{action['y_px']}")
            else:
                raise ValueError(f"unexpected action {kind}")
        if any("ads.petal-bench.test" in row["url"] for row in workload["responses"]) and bool(self.ads) == filtering:
            raise RuntimeError(f"Shields mismatch: {matrix} had {self.ads} advertising requests")
        print(f"prepared {len(self.urls)} tabs ({matrix}) pid={self.browser.pid}", file=sys.stderr)
        reply("ready", pid=self.browser.pid, matrix=matrix)

    def probe(self):
        raw = subprocess.check_output([self.paths.sampler, "--mode", "probe", "--pid",
                                       str(self.browser.pid)])
        return json.loads(raw)

    def observe(self):
        tree = self.probe()
        # The generic Windows process-tree probe measures every descendant, but does not
        # classify WebView2's renderer role. Read command lines only for observed children.
        ids = [row["pid"] for row in tree["processes"] if row["pid"] != self.browser.pid]
        renderers = 0
        if ids:
            where = " OR ".join(f"ProcessId = {pid}" for pid in ids)
            count = subprocess.check_output([
                "powershell", "-NoProfile", "-Command",
                f'@(Get-CimInstance Win32_Process -Filter "{where}" | '
                "Where-Object { $_.CommandLine -match '(?:^| )--type=renderer(?: |$)' }).Count",
            ], text=True)
            renderers = int(count.strip())
        # This request counter covers the fixture proxy. Host-level idle egress is separate.
        reply("observation", renderer_count=renderers,
              network_requests=self.requests, chrome_ui_uss_bytes=None)

    def close(self):
        if self.browser is None or self.browser.poll() is not None:
            return
        children = [(row["pid"], kernel.OpenProcess(0x100000, False, row["pid"]))
                    for row in self.probe()["processes"] if row["pid"] != self.browser.pid]
        try:
            dialog = self.find_window("#32770")
            if dialog:
                button = user.FindWindowExW(dialog, None, "Button", None)
                if button:
                    user.PostMessageW(button, 0xF5, 0, 0)
            hwnd = self.find_window("PetalChromeWnd")
            if hwnd:
                user.PostMessageW(hwnd, 16, 0, 0)
            deadline = time.monotonic() + 30
            while (status := self.browser.poll()) is None and time.monotonic() < deadline:
                dialog = self.find_window("#32770")
                if dialog:
                    text = user.FindWindowExW(dialog, None, "Static", None)
                    while text:
                        message = c.create_unicode_buffer(2048)
                        send(text, 13, len(message), c.addressof(message))
                        if message.value:
                            print(f"shutdown dialog: {message.value}", file=sys.stderr)
                        text = user.FindWindowExW(dialog, text, "Static", None)
                    button = user.FindWindowExW(dialog, None, "Button", None)
                    if button:
                        user.PostMessageW(button, 0xF5, 0, 0)
                time.sleep(0.1)
            if status is None:
                self.browser.terminate()
                self.browser.wait()
                raise RuntimeError("Petal did not close within 30 seconds")
            if status:
                raise RuntimeError(f"Petal shutdown returned {status}")
            pending = [pid for pid, handle in children
                       if handle and kernel.WaitForSingleObject(handle, 1000) != 0]
            if pending:
                raise RuntimeError(f"Petal descendants still running: {pending}")
        finally:
            for _, handle in children:
                if handle:
                    kernel.CloseHandle(handle)

    def cleanup(self):
        try:
            self.close()
        finally:
            if self.server:
                self.server.shutdown()
                self.server.server_close()
                self.server = None


def soak(trial, output, seconds):
    responses = [{"url": f"https://site-{i}.test/tab/{i}", "content_type": "text/html",
                  "body": f"<title>Petal soak {i}</title><main style='height:1800px'>{i}</main>"}
                 for i in range(1, 9)]
    actions = []
    for tab, response in enumerate(responses, 1):
        actions.extend([{"action": "open-tab", "tab_id": tab, "url": response["url"]},
                        {"action": "await-load", "tab_id": tab}])
    responses.append({"url": "https://soak.test/churn", "content_type": "text/html",
                      "body": "<title>Petal soak churn</title>"})
    trial.prepare({"case": {"matrix": "adblock-off"},
                   "workload": {"responses": responses, "actions": actions}})
    started = time.monotonic()
    cycles = 0
    with output.open("x", encoding="utf-8") as log:
        while True:
            elapsed = time.monotonic() - started
            tree = trial.probe()
            wal = trial.profile / "Petal/petal.sqlite3-wal"
            pids = ",".join(str(row["pid"]) for row in tree["processes"])
            context = subprocess.run([
                "powershell", "-NoProfile", "-Command",
                "$pidsUnderTest=@(" + pids + "); "
                "$gpu=@(Get-CimInstance Win32_PerfFormattedData_GPUPerformanceCounters_GPUProcessMemory "
                "| Where-Object { $_.Name -match '^pid_([0-9]+)_' -and [int]$Matches[1] -in $pidsUnderTest } "
                "| Select-Object Name,SharedUsage,DedicatedUsage); "
                "$commit=(Get-CimInstance Win32_PerfFormattedData_PerfOS_Memory).CommittedBytes; "
                "@{gpu=$gpu;system_commit=$commit} | ConvertTo-Json -Compress",
            ], check=True, capture_output=True, text=True)
            try:
                wal_bytes = wal.stat().st_size
            except FileNotFoundError:
                wal_bytes = 0
            log.write(json.dumps({"elapsed_secs": elapsed, "cycles": cycles,
                                  "wal_bytes": wal_bytes, "memory": tree,
                                  "context": json.loads(context.stdout)}) + "\n")
            log.flush()
            if elapsed >= seconds:
                break
            tab = cycles % 8 + 1
            trial.activate(tab)
            original = trial.urls[tab]
            trial.loaded.discard(original)
            trial.chord(ord("R"))
            trial.wait(lambda: original in trial.loaded, f"soak reloading tab {tab}")
            trial.chord(ord("T"))
            trial.wait(lambda: not trial.address(), "opening churn tab")
            churn = "http://soak.test/churn"
            trial.loaded.discard(churn)
            trial.navigate(churn)
            trial.wait(lambda: churn in trial.loaded, "loading churn tab")
            trial.chord(ord("W"))
            expected = list(trial.urls)[-1]
            trial.wait(lambda: trial.address().split("#")[0] == trial.urls[expected], "closing churn tab")
            trial.active = expected
            cycles += 1
            time.sleep(max(0, min(cycles * 60, seconds) - (time.monotonic() - started)))
    trial.close()
    reply("done", cycles=cycles)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("browser", "sampler", "compiler"):
        parser.add_argument("--" + name, required=True, type=lambda path: Path(path).resolve(strict=True))
    parser.add_argument("--soak-output", type=Path)
    parser.add_argument("--soak-seconds", type=int, default=14_400)
    paths = parser.parse_args()
    with TemporaryDirectory(prefix="petal-replay-") as scratch:
        trial = Trial(paths, Path(scratch))
        try:
            if paths.soak_output:
                # Hold the PC awake for this run only and leave display power policy alone.
                if not kernel.SetThreadExecutionState(0x80000001):
                    raise c.WinError(c.get_last_error())
                try:
                    soak(trial, paths.soak_output, paths.soak_seconds)
                finally:
                    kernel.SetThreadExecutionState(0x80000000)
                return 0
            for line in sys.stdin:
                request = json.loads(line)
                if request.get("protocol") != 1:
                    raise ValueError("unsupported protocol")
                if request["command"] == "prepare":
                    trial.prepare(request)
                elif request["command"] == "observe":
                    trial.observe()
                elif request["command"] == "shutdown":
                    trial.cleanup()
                    reply("done")
                    return 0
                else:
                    raise ValueError("unsupported command")
        except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
            reply("error", message=str(error))
            return 1
        finally:
            trial.cleanup()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
