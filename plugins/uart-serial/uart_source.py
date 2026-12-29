#!/usr/bin/env python3
"""Zero-dependency Linux UART/VCOM source plugin for Haltd.

Reads raw bytes from a serial port (e.g. J-Link VCOM `/dev/ttyACM0`) in raw 8N1 mode
using stdlib `termios` + `select` and injects them into Haltd's unified external byte
channel (`ch >= 16`) via `source.register` / `source.pushBytes`.

Environment variables:
  HALTD_DAEMON_URL   Daemon base URL (default: http://127.0.0.1:47210)
  HALTD_PLUGIN_TOKEN Bearer token minted by PluginSupervisor
  HALTD_PLUGIN_ID    Owner plugin ID (default: haltd.source.uart-serial)
  HALTD_UART_PORT    Serial device path (default: /dev/ttyACM0)
  HALTD_UART_BAUD    Baud rate (default: 115200)
  HALTD_UART_NAME    Channel display name (default: uart1)
  HALTD_UART_CHANNEL Optional explicit channel number (>= 16)
"""

from __future__ import annotations

import base64
import json
import os
import select
import signal
import sys
import termios
import time
import urllib.error
import urllib.request
from typing import Any

BAUD_MAP: dict[int, int] = {
    9600: termios.B9600,
    19200: termios.B19200,
    38400: termios.B38400,
    57600: termios.B57600,
    115200: termios.B115200,
    230400: termios.B230400,
    460800: termios.B460800,
    921600: termios.B921600,
    1000000: termios.B1000000,
    2000000: termios.B2000000,
}


def configure_raw_serial(fd: int, baud: int) -> None:
    """Configure an open serial file descriptor for raw 8N1 non-blocking I/O."""
    speed = BAUD_MAP.get(baud)
    if speed is None:
        raise ValueError(f"unsupported baud rate {baud}; supported: {sorted(BAUD_MAP)}")
    attrs = termios.tcgetattr(fd)
    # Raw mode: disable input/output/line processing and software flow control.
    attrs[0] &= ~(
        termios.IGNBRK
        | termios.BRKINT
        | termios.PARMRK
        | termios.ISTRIP
        | termios.INLCR
        | termios.IGNCR
        | termios.ICRNL
        | termios.IXON
        | termios.IXOFF
        | termios.IXANY
    )
    attrs[1] &= ~termios.OPOST
    attrs[2] = (attrs[2] & ~(termios.CSIZE | termios.PARENB | termios.CSTOPB)) | termios.CS8 | termios.CREAD | termios.CLOCAL
    attrs[3] &= ~(termios.ECHO | termios.ECHONL | termios.ICANON | termios.ISIG | termios.IEXTEN)
    attrs[4] = speed
    attrs[5] = speed
    attrs[6][termios.VMIN] = 0
    attrs[6][termios.VTIME] = 0
    termios.tcsetattr(fd, termios.TCSANOW, attrs)


def rpc_call(url: str, token: str, method: str, params: dict[str, Any]) -> dict[str, Any]:
    payload = dict(params)
    if token:
        payload["_pluginToken"] = token
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": payload}).encode("utf-8")
    req = urllib.request.Request(
        f"{url.rstrip('/')}/api/rpc",
        data=body,
        headers={"Content-Type": "application/json"},
    )
    with urllib.request.urlopen(req, timeout=5) as resp:
        parsed: dict[str, Any] = json.loads(resp.read().decode("utf-8"))
    if "error" in parsed:
        raise RuntimeError(f"RPC {method} error: {parsed['error']}")
    return parsed.get("result", {})


def main() -> None:
    url = os.environ.get("HALTD_DAEMON_URL", "http://127.0.0.1:47210")
    token = os.environ.get("HALTD_PLUGIN_TOKEN", "")
    owner = os.environ.get("HALTD_PLUGIN_ID", "haltd.source.uart-serial")
    port = os.environ.get("HALTD_UART_PORT", "/dev/ttyACM0")
    baud = int(os.environ.get("HALTD_UART_BAUD", "115200"))
    name = os.environ.get("HALTD_UART_NAME", "uart1")
    explicit_ch = os.environ.get("HALTD_UART_CHANNEL", "").strip()

    stop = False

    def on_signal(_signum: int, _frame: Any) -> None:
        nonlocal stop
        stop = True

    signal.signal(signal.SIGTERM, on_signal)
    signal.signal(signal.SIGINT, on_signal)

    fd = os.open(port, os.O_RDONLY | os.O_NOCTTY | os.O_NONBLOCK)
    channel: int | None = None
    try:
        configure_raw_serial(fd, baud)
        reg_params: dict[str, Any] = {
            "kind": "bytes",
            "name": name,
            "role": "source",
            "sourceGroup": "uart",
            "ownerId": owner,
        }
        if explicit_ch:
            reg_params["channel"] = int(explicit_ch)
        reg = rpc_call(url, token, "source.register", reg_params)
        channel = int(reg["channel"])

        buf = bytearray()
        last_flush = time.monotonic()
        while not stop:
            ready, _, _ = select.select([fd], [], [], 0.02)
            if ready:
                try:
                    chunk = os.read(fd, 4096)
                except BlockingIOError:
                    chunk = b""
                if chunk:
                    buf.extend(chunk)
            now = time.monotonic()
            if buf and (len(buf) >= 1024 or (now - last_flush) >= 0.015):
                data = bytes(buf)
                buf.clear()
                last_flush = now
                rpc_call(
                    url,
                    token,
                    "source.pushBytes",
                    {
                        "channel": channel,
                        "bytesBase64": base64.b64encode(data).decode("ascii"),
                        "readBoundary": True,
                    },
                )
    finally:
        os.close(fd)
        if channel is not None:
            try:
                rpc_call(url, token, "source.unregister", {"channel": channel})
            except (OSError, RuntimeError, urllib.error.URLError):
                pass


if __name__ == "__main__":
    try:
        main()
    except Exception as exc:
        sys.stderr.write(f"uart-serial source failed: {exc}\n")
        sys.exit(1)
