"""A TCP proxy that records each connection: <n>.c2s and <n>.s2c.

Usage: recproxy.py LISTEN_PORT SERVER_PORT OUT_DIR
"""
import socket, threading, sys, os
lport, rport, outdir = int(sys.argv[1]), int(sys.argv[2]), sys.argv[3]
srv = socket.socket(); srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
srv.bind(("127.0.0.1", lport)); srv.listen(8)
n = 0
def pump(a, b, f):
    try:
        while True:
            d = a.recv(65536)
            if not d: break
            f.write(d); f.flush(); b.sendall(d)
    except OSError: pass
    try: b.shutdown(socket.SHUT_WR)
    except OSError: pass
while True:
    c, _ = srv.accept(); n += 1
    s = socket.create_connection(("127.0.0.1", rport))
    fc = open(os.path.join(outdir, f"{n}.c2s"), "wb"); fs = open(os.path.join(outdir, f"{n}.s2c"), "wb")
    threading.Thread(target=pump, args=(c, s, fc), daemon=True).start()
    threading.Thread(target=pump, args=(s, c, fs), daemon=True).start()
