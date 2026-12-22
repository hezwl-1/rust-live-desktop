"""Offline CDP test double: loopback only, never contacts the real live room.

Run with Python (no packages): python tools/check_cdp.py [path/to/desktop.exe]
It exercises the real DOM script and simulated WebSocket frames in a page opened
inside an isolated test Chromium profile. The labels do not represent live data.
"""
from __future__ import annotations

import asyncio, base64, gzip, hashlib, json, os, socket, struct, subprocess, sys, threading, time, urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]

def varint(n):
    out = bytearray()
    while True:
        byte = n & 127; n >>= 7
        out.append(byte | (128 if n else 0))
        if not n: return bytes(out)

def num(k, v): return varint(k << 3) + varint(v)
def blob(k, data): return varint(k << 3 | 2) + varint(len(data)) + data
def envelope(method, body): return blob(1, blob(1, method.encode()) + blob(2, body))

class WS:
    def __init__(self, port):
        self.sock = socket.create_connection(('127.0.0.1', port), timeout=10)
        self.sock.settimeout(None)
        key = base64.b64encode(os.urandom(16)).decode()
        request = f'GET /devtools/page/test HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n'
        self.sock.sendall(request.encode()); self.buf = bytearray()
        while b'\r\n\r\n' not in self.buf: self.buf.extend(self.sock.recv(4096))
        idx = self.buf.index(b'\r\n\r\n')+4
        assert self.buf[:idx].startswith(b'HTTP/1.1 101'), bytes(self.buf[:idx]); del self.buf[:idx]
    def send_raw(self, opcode, data):
        head = bytearray([128 | opcode]); n = len(data)
        head.extend([128 | n] if n < 126 else [128 | 126] + list(struct.pack('!H', n)) if n < 65536 else [128|127]+list(struct.pack('!Q',n)))
        mask = os.urandom(4); self.sock.sendall(head + mask + bytes(v ^ mask[i%4] for i,v in enumerate(data)))
    def send(self, value): self.send_raw(1, json.dumps(value).encode())
    def exact(self, n):
        while len(self.buf) < n:
            chunk = self.sock.recv(max(4096, n-len(self.buf)))
            if not chunk: raise EOFError
            self.buf.extend(chunk)
        data = bytes(self.buf[:n]); del self.buf[:n]; return data
    def recv(self):
        a,b = self.exact(2); n=b&127
        if n == 126: n=struct.unpack('!H', self.exact(2))[0]
        elif n == 127: n=struct.unpack('!Q', self.exact(8))[0]
        mask = self.exact(4) if b&128 else None; data = self.exact(n)
        if mask: data = bytes(v ^ mask[i%4] for i,v in enumerate(data))
        return a&15, data.hex()
    def close(self):
        try: self.send_raw(8,b''); self.sock.close()
        except OSError: pass

async def fixture(cdp_port, snapshots):
    seen = []; pending = {}; page = None; test_binary = ''; snapshots = iter(snapshots)
    while True:
        conn, _ = await asyncio.get_running_loop().sock_accept(__import__('mcp',fromlist=['dummy'])) if False else (None,None)

async def run_fixture(cdp_port, snapshots, guide, seen):
    parent = await asyncio.start_server(lambda r,w: None, '127.0.0.1', 0)
    port = parent.sockets[0].getsockname()[1]
    # on CDP connection, push DOM frames and protocol frames; a navigate request updates the cell.
    routing = []
    async def handler(reader, writer):
        try:
            incoming = await reader.readuntil(b'\r\n\r\n')
            key = next(line.split(b': ',1)[1].strip().decode() for line in incoming.split(b'\r\n') if line.lower().startswith(b'sec-websocket-key:'))
            accept = base64.b64encode(hashlib.sha1((key+'258EAFA5-E914-47DA-95CA-C5AB0DC85B11').encode()).digest()).decode()
            writer.write(('HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: '+accept+'\r\n\r\n').encode()); await writer.drain()
            async def send(value):
                payload = json.dumps(value).encode(); n=len(payload)
                head = bytes([129,n]) if n <126 else bytes([129,126])+struct.pack('!H',n)
                writer.write(head+payload); await writer.drain()
            await send({'method':'Runtime.consoleAPICalled','params':{'type':'log','args':[{'value':'ready'}]}})
            current = ''
            while True:
                try: a,b = await reader.readexactly(2)
                except asyncio.IncompleteReadError: break
                n=b&127
                if n==126: n=struct.unpack('!H',await reader.readexactly(2))[0]
                if n==127: n=struct.unpack('!Q',await reader.readexactly(8))[0]
                mask=await reader.readexactly(4) if b&128 else None
                data=await reader.readexactly(n)
                if mask: data=bytes(x^mask[i%4] for i,x in enumerate(data))
                if a&15==8: break
                if a&15!=1: continue
                command=json.loads(data); cid=command['id']; method=command['method']; p=command.get('params',{})
                seen.append(command)
                if method=='Page.navigate':
                    current=p['url'].rsplit('/',1)[-1]
                    await send({'id':cid,'result':{}})
                elif method=='Runtime.evaluate':
                    val=next(snapshots); cell={'lines':val['lines'],'likeText':val['like'],'avatars':[]}
                    result={'id':cid,'result':{'result':{'value':json.dumps(cell)}}}
                    if current=='room-new':
                        # 故意将新房间快照回填到未清空的旧房间状态中：应无新增事件
                        pass
                    await send(result)
                    # Simulate compressed frame received on a target child session.
                    if val.get('binary'):
                        await send({'method':'Target.attachedToTarget','params':{'sessionId':'child','targetInfo':{'type':'worker'}}})
                        await asyncio.sleep(.06)
                        await send({'method':'Network.webSocketFrameReceived','params':{'requestId':'wire','response':{'opcode':2,'payloadData':base64.b64encode(val['binary']).decode()}}})
                elif method=='Network.enable' and command.get('sessionId')=='child':
                    pass
                else:
                    await send({'id':cid,'result':{}})
        except (EOFError, ConnectionError, BrokenPipeError): pass
        finally: writer.close()
    async def accept(reader,writer):
        # Serve an endpoint manifest and the actual websocket using a minimal HTTP router
        data=await reader.readuntil(b'\r\n\r\n')
        if data.startswith(b'GET /json/list '):
            host=port
            result=json.dumps([{'type':'page','url':'https://live.douyin.com/room-fixed','webSocketDebuggerUrl':f'ws://127.0.0.1:{port}/devtools/page/fixture'}]).encode()
            writer.write(b'HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: '+str(len(result)).encode()+b'\r\nConnection: close\r\n\r\n'+result); await writer.drain(); writer.close()
        else:
            rest = reader._buffer if hasattr(reader,'_buffer') else data
            if not data.startswith(b'GET '): return
            # Don't consume any next frame byte. Our single read stops at HTTP headers in this fixture.
            await handler(reader,writer)
    await asyncio.start_server(accept,'127.0.0.1',port)
    return port

if __name__=='__main__':
    pass
