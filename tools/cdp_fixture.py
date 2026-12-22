"""Synthetic CDP and event-sink test double; loopback only, never a live room.

Runs the fixture while a real CollectorHandle (not the browser) receives test frames.
No page navigation to live.douyin.com, no Douyin login, no HTTP platform requests.
"""
from __future__ import annotations

import asyncio
import base64
import gzip
import hashlib
import json
import struct
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
try:
    sys.stdout.reconfigure(line_buffering=True)
except Exception:
    pass


def varint(n: int) -> bytes:
    result = bytearray()
    while True:
        result.append((n & 127) | (128 if n > 127 else 0))
        n >>= 7
        if not n:
            return bytes(result)


def num(field: int, value: int) -> bytes:
    return varint(field << 3) + varint(value)


def blob(field: int, data: bytes) -> bytes:
    return varint(field << 3 | 2) + varint(len(data)) + data


def envelope(method: str, body: bytes) -> bytes:
    return blob(1, blob(1, method.encode()) + blob(2, body))


def ws_frame(payload: bytes, opcode: int = 1) -> bytes:
    size = len(payload)
    if size < 126:
        header = bytes([128 | opcode, size])
    elif size < 65536:
        header = bytes([128 | opcode, 126]) + struct.pack("!H", size)
    else:
        header = bytes([128 | opcode, 127]) + struct.pack("!Q", size)
    return header + payload


async def run_fixture(ready_port: asyncio.Future, log: list[str]) -> None:
    port = 0

    async def handler(reader: asyncio.StreamReader, writer: asyncio.StreamWriter, headers: bytes | None = None) -> None:
        try:
            if headers is None:
                headers = await reader.readuntil(b"\r\n\r\n")
            key = next(
                line.split(b":", 1)[1].strip().decode()
                for line in headers.split(b"\r\n")
                if line.lower().startswith(b"sec-websocket-key:")
            )
            accept = base64.b64encode(hashlib.sha1((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()).digest()).decode()
            writer.write(("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: " + accept + "\r\n\r\n").encode())
            await writer.drain()

            async def send(value: dict) -> None:
                writer.write(ws_frame(json.dumps(value).encode()))
                await writer.drain()

            # An unsolicited notification exercises response-id filtering.
            await send({"method": "Runtime.consoleAPICalled", "params": {"type": "log", "args": [{"value": "fixture ready"}]}})
            current, polls = "", 0
            while True:
                first, second = await reader.readexactly(2)
                size = second & 127
                if size == 126:
                    size = struct.unpack("!H", await reader.readexactly(2))[0]
                elif size == 127:
                    size = struct.unpack("!Q", await reader.readexactly(8))[0]
                mask = await reader.readexactly(4) if second & 128 else None
                data = bytearray(await reader.readexactly(size))
                if mask:
                    for i in range(size):
                        data[i] ^= mask[i % 4]
                opcode = first & 15
                if opcode == 8:
                    break
                if opcode == 9:
                    writer.write(ws_frame(bytes(data), 10))
                    await writer.drain()
                    continue
                if opcode != 1:
                    continue
                cmd = json.loads(data)
                method, params, cid = cmd["method"], cmd.get("params", {}), cmd["id"]
                if method == "Page.navigate":
                    current = params["url"].rsplit("/", 1)[-1]
                    polls = 0
                    log.append("navigate " + current)
                    await send({"id": cid, "result": {}})
                elif method == "Runtime.evaluate":
                    assert isinstance(params.get("expression", ""), str) and len(params["expression"]) > 0
                    lines, likes = [], None
                    if current == "room-fixed" and polls == 0:
                        lines, likes = ["甲：旧消息"], "10"
                    elif current == "room-fixed" and polls <= 2:
                        lines = ["甲：旧消息", "甲：新消息", "乙：叠加点赞"]
                        if polls == 2:
                            # 礼物行使用带空格的「× 2」形式，覆盖紧凑回退解析（真实页面常见写法）。
                            lines.append("丙送出了 嘉年华 ×2")
                        likes = "14"
                    elif current == "room-second":
                        lines, likes = ["甲：旧消息", "丙：另一个房间弹幕"], "100"
                    polls += 1
                    cell = {"lines": lines, "likeText": likes, "avatars": []}
                    await send({"id": cid, "result": {"result": {"value": json.dumps(cell)}}})
                    if current == "room-fixed" and polls == 2:
                        avatar = "https://p3.douyinpic.com/aweme-avatar/tos-cn-avt-0015_abc~c5_100x100.jpeg"
                        user = num(1, 4138) + blob(3, "协议测试观众".encode()) + blob(9, blob(1, avatar.encode())) + num(2, 1)
                        body = blob(1, user) + num(2, 5)
                        frame = gzip.compress(envelope("WebcastLikeMessage", body))
                        data = base64.b64encode(frame).decode()
                        await send({"method": "Target.attachedToTarget", "params": {"sessionId": "child", "targetInfo": {"type": "worker"}}})
                        # Immediately follow attach with data to verify lazy Network.enable keeps it.
                        await send({"method": "Network.webSocketFrameReceived", "params": {"requestId": "wire", "response": {"opcode": 2, "payloadData": data}}})
                        # Synthetic gift (display struct in field 2, count field 5, combo id field 6),
                        # two repeated combo ticks, then a chat message (field 3 text).
                        gift_user = num(1, 4139) + blob(3, "礼物测试观众".encode()) + blob(9, blob(1, avatar.encode())) + num(2, 1)
                        display = blob(1, "嘉年华".encode()) + blob(2, b"gift-id")
                        for count, combo in ((3, 777), (3, 777), (5, 777)):
                            tick = blob(1, gift_user) + blob(2, display) + num(5, count) + num(6, combo)
                            gift_frame = gzip.compress(envelope("WebcastGiftMessage", tick))
                            payload = base64.b64encode(gift_frame).decode()
                            await send({"method": "Network.webSocketFrameReceived", "params": {"requestId": "wire", "response": {"opcode": 2, "payloadData": payload}}})
                        chat_user = num(1, 4140) + blob(3, "弹幕测试观众".encode()) + blob(9, blob(1, avatar.encode())) + num(2, 1)
                        chat_body = blob(1, chat_user) + blob(3, "协议弹幕测试".encode())
                        chat_frame = gzip.compress(envelope("WebcastChatMessage", chat_body))
                        await send({"method": "Network.webSocketFrameReceived", "params": {"requestId": "wire", "response": {"opcode": 2, "payloadData": base64.b64encode(chat_frame).decode()}}})
                elif method == "Network.enable" and cmd.get("sessionId") == "child":
                    log.append("child network enabled")
                    await send({"id": cid, "result": {}})
                else:
                    await send({"id": cid, "result": {}})
        except (asyncio.IncompleteReadError, EOFError, ConnectionError):
            pass
        except Exception as exc:
            log.append(repr(exc))
        finally:
            writer.close()

    async def accept(reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        try:
            headers = await reader.readuntil(b"\r\n\r\n")
            if headers.startswith(b"GET /json/list "):
                url = f"ws://127.0.0.1:{port}/devtools/page/fixture"
                result = json.dumps([{"type": "page", "url": "https://live.douyin.com/room-fixed", "webSocketDebuggerUrl": url}]).encode()
                writer.write(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: " + str(len(result)).encode() + b"\r\nConnection: close\r\n\r\n" + result)
                await writer.drain()
                writer.close()
            elif headers.startswith(b"GET /devtools/page/fixture "):
                await handler(reader, writer, headers)
            else:
                writer.close()
        except (asyncio.IncompleteReadError, ConnectionError):
            writer.close()

    server = await asyncio.start_server(accept, "127.0.0.1", 0)
    actual_port = server.sockets[0].getsockname()[1]
    ready_port.set_result(f"ws://127.0.0.1:{actual_port}/devtools/page/fixture")
    async with server:
        await server.serve_forever()


def main() -> None:
    async def serve() -> None:
        ready = asyncio.get_running_loop().create_future()
        log: list[str] = []
        task = asyncio.create_task(run_fixture(ready, log))
        url = await ready
        sys.stdout.write(json.dumps({"fixture_cdp_url": url}) + "\n")
        sys.stdout.flush()
        try:
            await task
        except (asyncio.CancelledError, KeyboardInterrupt):
            task.cancel()
    try:
        asyncio.run(serve())
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    if sys.argv[1:2] == ["--selftest"]:
        import inspect
        assert inspect.iscoroutinefunction(run_fixture)
        print("fixture module loaded: Python CDP loopback test double")
    else:
        main()
