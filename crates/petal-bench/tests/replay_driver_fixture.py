"""Local replay transport fixture backed by a real idle process, with no browser."""

import json
from pathlib import Path
import subprocess
import sys


def reply(event, **fields):
    print(json.dumps({"protocol": 1, "event": event, **fields}), flush=True)


def stop_worker(worker):
    try:
        worker.stdin.close()
        status = worker.wait(timeout=5)
    except (OSError, subprocess.TimeoutExpired):
        worker.kill()
        worker.wait()
        raise
    if status:
        raise RuntimeError(f"fixture process exited with {status}")


def drive():
    worker = None
    expected_sample = 1
    try:
        for frame in sys.stdin:
            command = json.loads(frame)
            if command["protocol"] != 1:
                raise ValueError("unexpected protocol version")
            match command["command"]:
                case "prepare":
                    if worker is not None or command["case"]["workload"] != "idle-startup":
                        raise ValueError("fixture supports a single idle-startup trial")
                    if command["workload"]["network"] != "disabled":
                        raise ValueError("idle workload must disable network")
                    worker = subprocess.Popen(
                        [sys.executable, str(Path(__file__).resolve()), "--fixture-process"],
                        stdin=subprocess.PIPE,
                        stdout=subprocess.PIPE,
                        text=True,
                    )
                    if worker.stdout.readline().strip() != "ready":
                        raise RuntimeError("fixture process did not become ready")
                    reply("ready", pid=worker.pid, matrix=command["case"]["matrix"])
                case "observe":
                    if worker is None or command["sample"] != expected_sample:
                        raise ValueError("unexpected sample index")
                    expected_sample += 1
                    reply("observation", renderer_count=0, network_requests=0)
                case "shutdown":
                    if worker is None:
                        raise ValueError("shutdown requires a prepared fixture")
                    stop_worker(worker)
                    worker = None
                    reply("done")
                    return 0
                case _:
                    raise ValueError("unexpected replay command")
    finally:
        if worker is not None and worker.poll() is None:
            stop_worker(worker)
    return 1


if __name__ == "__main__":
    if sys.argv[1:] == ["--fixture-process"]:
        pages = bytearray(b"x" * (4 * 1024 * 1024))
        print("ready", flush=True)
        sys.stdin.read()
        assert pages[0] == ord("x")
    else:
        try:
            raise SystemExit(drive())
        except (KeyError, OSError, RuntimeError, ValueError) as error:
            reply("error", message=str(error))
            raise SystemExit(1)
