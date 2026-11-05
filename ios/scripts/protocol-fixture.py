#!/usr/bin/env python3
"""Local-only plutosatd 1.6 protocol fixture. No hardware or RF access.
Echoes native encoded uplink AUs to RX 0 and TX preview to test full duplex.
"""
import base64, hashlib, json, math, os, socket, struct, threading, time
from http.server import ThreadingHTTPServer, BaseHTTPRequestHandler

lock = threading.RLock()
clients = set()
rxconfig = dict(offset_hz=1250000, sym_rate=333000, modcod="auto", pilots=False, rolloff=.35, gold=0, iterations=30, ddc_gain=4, auto_start=False)
txconfig = dict(freq_hz=2405500000, offset_hz=1250000, sym_rate=333000, modcod="qpsk2/3", pilots=False, rolloff=.35, gold=0, atten_db=30, callsign="TEST", video_codec="h264", audio_codec="aac", carrier_only=False, timeout_s=900, heartbeat_s=3)
limits = dict(band_min_hz=2401500000, band_max_hz=2409500000, atten_max_db=89.75)
plan = dict(video_bps=310000, audio_bps=24000, frame_ms=97.5, modcod="qpsk2/3", mux=dict(queue_max_ms=1000), recommended=dict(width=640,height=360,fps=20,keyint_s=2))
radio = dict(rx_lo_hz=744500000,lnb_lo_hz=9750000000,adc_rate_hz=12000000,gain_mode="slow_attack",gain_db=40,rf_bandwidth_hz=12000000,loopback="digital")
state = "off"
running = [False, False]

def txslot(): return dict(slot=0,available=True,state=state,config=txconfig.copy(),limits=limits,plan=plan,status=dict(state=state))
def broadcast(j):
    for c in list(clients):
        try: c.send_json(j)
        except OSError: pass

def change(value):
    global state
    state = value
    broadcast(dict(type="tx.state",slot=0,state=value,reason="fixture"))

def read_exact(s, n):
    data = b""
    while len(data) < n:
        part = s.recv(n-len(data))
        if not part: raise EOFError()
        data += part
    return data

class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, *a): pass
    def response(self, obj, status=200):
        body = json.dumps(obj).encode(); self.send_response(status); self.send_header("Content-Type","application/json"); self.send_header("Content-Length",str(len(body))); self.end_headers(); self.wfile.write(body)
    def do_GET(self):
        if self.headers.get("Upgrade","").lower() == "websocket": return self.websocket()
        path = self.path.split("?")[0]
        if path == "/test/health": return self.response({"fixture":True,"pid":os.getpid()})
        if path == "/api/session": return self.response(dict(role="admin" if self.headers.get("Authorization") == "Bearer fixture-admin" else "user", login_required=False, admin_available=True))
        if path == "/api/info": return self.response(dict(server="plutosatd fixture",protocol=1,hardware="sim",adc_rate_hz=12000000,rx_core=dict(version="2.0.0"),sym_rate=dict(total_max=2280000)))
        if path == "/api/radio": return self.response(radio)
        if path in ["/api/rx/0", "/api/rx/1"]:
            n=int(path[-1]); return self.response(dict(slot=n,available=True,running=running[n],config=rxconfig.copy(),status=dict(slot=n,state="idle",running=running[n])))
        if path == "/api/tx/0": return self.response(txslot())
        if path == "/api/tx/plan/table": return self.response([plan])
        if path == "/api/nb": return self.response(dict(available=True,enabled=True,centre_hz=739750000,smeter_cal_db=-24,defaults=dict(freq_hz=739700000,mode="usb",filter_hz=2700,agc="medium"),sessions=[]))
        if path == "/api/ft8": return self.response(dict(state="off",enabled=False,mode="FT8",config=dict(enabled=False,mode="FT8",freq_hz=739544000)))
        if path == "/api/ft8/decodes": return self.response(dict(decodes=[]))
        if path.endswith("/udp"): return self.response(dict(enabled=False,dest="239.255.10.1:1234",ttl=1,interface=None,packets_per_datagram=7))
        return self.response({})
    def do_POST(self):
        body=json.loads(self.rfile.read(int(self.headers.get("Content-Length",0))) or b"{}")
        if self.path == "/api/login": return self.response(dict(role="admin",token="fixture-admin",expires_in=3600))
        if self.path == "/api/tx/0/off": change("off"); return self.response(txslot())
        if self.path.startswith("/api/rx/"):
            n=int(self.path.split("/")[3]); running[n] = self.path.endswith("/start"); return self.response(dict(slot=n,available=True,running=running[n],config=rxconfig.copy()))
        self.response({})
    def do_PUT(self):
        body=json.loads(self.rfile.read(int(self.headers.get("Content-Length",0))) or b"{}")
        if self.path == "/api/tx/0/config": txconfig.update(body); return self.response(txslot())
        if self.path.startswith("/api/rx/"):
            rxconfig.update(body); n=int(self.path.split("/")[3]); return self.response(dict(slot=n,available=True,running=running[n],config=rxconfig.copy()))
        self.response(body)
    def send_ws(self, data, opcode=1):
        with self.ws_lock:
            size=len(data); header=bytes([0x80|opcode])
            header += bytes([size]) if size<126 else b"\x7e"+struct.pack("!H",size) if size<65536 else b"\x7f"+struct.pack("!Q",size)
            self.connection.sendall(header+data)
    def send_json(self,j): self.send_ws(json.dumps(j).encode())
    def websocket(self):
        key=self.headers["Sec-WebSocket-Key"]
        self.send_response(101); self.send_header("Upgrade","websocket"); self.send_header("Connection","Upgrade"); self.send_header("Sec-WebSocket-Accept",base64.b64encode(hashlib.sha1((key+"258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()).digest()).decode()); self.end_headers()
        self.ws_lock=threading.Lock(); self.streams=set(); self.epoch=1; self.last_heartbeat=time.monotonic(); self.controller=self.path == "/ws/tx"; self.nb=None; self.audio_rate=48000
        clients.add(self)
        self.send_json(dict(type="tx.hello" if self.controller else "hello",protocol=1,protocol_minor=6,role="admin",client=id(self),slot=txslot()))
        try:
            while True:
                h=read_exact(self.connection,2); opcode=h[0]&15; n=h[1]&127
                if n==126:n=struct.unpack("!H",read_exact(self.connection,2))[0]
                if n==127:n=struct.unpack("!Q",read_exact(self.connection,8))[0]
                if n>8*1024*1024: raise EOFError()
                mask=read_exact(self.connection,4) if h[1]&128 else None
                payload=read_exact(self.connection,n)
                if mask:payload=bytes(b^mask[i%4] for i,b in enumerate(payload))
                if opcode==8:break
                if opcode==9:self.send_ws(payload,10);continue
                if opcode==2:
                    if self.controller and state=="on_air":self.echo_media(payload)
                    continue
                if opcode!=1:continue
                j=json.loads(payload); typ=j.get("type"); rid=j.get("id",0)
                if typ=="subscribe":
                    self.streams.update(j["streams"]);self.send_json(dict(type="subscribed",streams=list(self.streams)));self.spectrum()
                elif typ=="unsubscribe":self.streams.difference_update(j["streams"])
                elif typ=="ping":self.send_json(dict(type="pong",id=rid,mono_us=int(time.monotonic()*1e6)))
                elif typ in ["nb.open","nb.set"]:
                    if not self.nb:self.nb=dict(id=1,channel=0,freq_hz=739700000,mode="usb",filter_hz=2700,agc="medium")
                    self.nb.update({k:v for k,v in j.items() if k not in ["type","id"]});self.nb["config"]=dict(freq_hz=self.nb["freq_hz"],cw_pitch_hz=700,manual_gain_db=50)
                    self.send_json(dict(self.nb,type="nb.session",request_id=rid))
                elif typ=="nb.close":self.nb=None;self.send_json(dict(type="nb.closed",id=1,reason="closed"))
                elif typ=="tx.stream":self.audio_rate=(j.get("audio") or {}).get("sample_rate",48000);self.send_json(dict(type="tx.ok",request_id=rid,state=state))
                elif typ=="tx.arm":
                    change("armed");summary=dict(txconfig,tx_lo_hz=txconfig["freq_hz"]-txconfig["offset_hz"],occupied_hz=450000,**limits);self.send_json(dict(type="tx.armed",request_id=rid,nonce="fixture-nonce",summary=summary))
                elif typ=="tx.on_air":
                    if j.get("confirm")!="fixture-nonce":self.send_json(dict(type="error",id=rid,message="not confirmed"));continue
                    change("on_air");self.send_json(dict(type="tx.ok",request_id=rid,state=state));self.send_json(dict(type="tx.keyframe",slot=0))
                elif typ=="tx.release":change("armed");self.send_json(dict(type="tx.ok",request_id=rid,state=state))
                elif typ=="tx.off":change("off");self.send_json(dict(type="tx.ok",request_id=rid,state=state))
                elif typ=="tx.heartbeat":self.last_heartbeat=time.monotonic()
        except (OSError,EOFError,ValueError):pass
        finally:
            clients.discard(self)
            if self.controller:change("off")
            self.close_connection=True
    def spectrum(self):
        if "spectrum" not in self.streams:return
        h=struct.pack("<BBBBHHIIqddffHBBI",1,4,0,0,56,2,1,512,0,744500000.,23437.5,-140.,.5,1,0,0,0)
        self.send_ws(h+bytes(int(70+30*math.sin(i/30)**2) for i in range(512)),2)
    def echo_media(self,p):
        if len(p)<32:return
        kind=p[1]-15;key=p[3];codec=struct.unpack_from("<H",p,6)[0];seq=struct.unpack_from("<I",p,8)[0];pts=int(struct.unpack_from("<q",p,16)[0]*.09)
        for c in list(clients):
            if c.controller:continue
            for source,prefix in [(0,"rx0"),(128,"tx0")]:
                if prefix+(".video" if kind==1 else ".audio") not in c.streams:continue
                h=bytearray(56);struct.pack_into("<BBBBHHIIq",h,0,1,kind,source,key,56,codec,seq,256,pts)
                if kind==2:struct.pack_into("<IHH",h,24,self.audio_rate,1,960 if codec==19 else 1024)
                struct.pack_into("<qqI",h,32,pts,int(time.monotonic()*1e6),1)
                try:c.send_ws(bytes(h)+p[32:],2)
                except OSError:pass

if __name__=="__main__":
    print("PlutoSAT local fixture: http://127.0.0.1:18480",flush=True)
    ThreadingHTTPServer(("127.0.0.1",18480),Handler).serve_forever()
